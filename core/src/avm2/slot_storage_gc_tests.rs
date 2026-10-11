// This module lives under player so it can drive complete and incremental GC.
use super::*;
use crate::avm2::object::{
    ScriptObject, ScriptObjectData, ScriptObjectHandle, ScriptObjectWrapper,
};
use crate::avm2::test_utils::slot_class_fixture;
use crate::avm2::{Activation, Class, Object, TObject, Value};
use crate::context::UpdateContext;
use crate::string::AvmString;
use gc_arena::{DynamicRoot, Gc, GcWeak, Rootable};
type WeakReceiver = DynamicRoot<Rootable![GcWeak<'_, ScriptObjectData<'_>>]>;
use std::time::Instant;

fn receiver<'gc>(
    context: &mut UpdateContext<'gc>,
    class: Class<'gc>,
    boxed: bool,
) -> ScriptObject<'gc> {
    let data = if boxed {
        ScriptObjectData::custom_new_boxed(class, None, class.vtable())
    } else {
        ScriptObjectData::custom_new(class, None, class.vtable())
    };
    ScriptObject(Gc::new(context.gc(), data))
}

#[test]
fn native_width_defaults_coercions_and_late_types_preserve_values() {
    let player = PlayerBuilder::new().build();
    player.lock().unwrap().mutate_with_update_context(|context| {
        let class = slot_class_fixture(context, None, "MixedSlots", &[Some("int"), Some("uint"), Some("Boolean"), Some("Number"), Some("String"), None, Some("Object"), Some("MissingUntilLater")]);
        let object = receiver(context, class, false);
        let stats = object.gc_base().storage_stats();
        assert_eq!(stats.slot_types[4], 7); // Still lazy; no forced resolution.
        if std::env::var_os("TRIMUI_DISABLE_TYPED_SLOTS").is_some() {
            assert_eq!(stats.slot_bytes, stats.slot_baseline_bytes);
            assert_eq!(stats.slot_gc_scan_entries, 8);
        } else {
            assert!(stats.slot_bytes < stats.slot_baseline_bytes);
            assert_eq!(stats.slot_gc_scan_entries, 4);
        }
        assert!(matches!(object.get_slot(0), Value::Integer(0)));
        assert!(matches!(object.get_slot(2), Value::Bool(false)));
        assert!(matches!(object.get_slot(3), Value::Number(n) if n.is_nan()));
        assert!(matches!(object.get_slot(4), Value::Null));
        assert!(matches!(object.get_slot(5), Value::Undefined));
        let mut activation = Activation::from_nothing(context);
        object.set_slot(0, Value::Number(-3.8), &mut activation).unwrap();
        object.set_slot(1, Value::Integer(-1), &mut activation).unwrap();
        object.set_slot(2, Value::Integer(1), &mut activation).unwrap();
        object.set_slot(3, Value::Number(-0.0), &mut activation).unwrap();
        object.set_slot(4, Value::Integer(42), &mut activation).unwrap();
        assert!(matches!(object.get_slot(0), Value::Integer(-3)));
        assert!(matches!(object.get_slot(1), Value::Number(n) if n == u32::MAX as f64));
        assert!(matches!(object.get_slot(2), Value::Bool(true)));
        assert!(matches!(object.get_slot(3), Value::Number(n) if n.to_bits() == (-0.0f64).to_bits()));
        assert!(matches!(object.get_slot(4), Value::String(s) if s == *b"42"));
        assert!(object.set_slot(7, Value::Null, &mut activation).is_err());
        let late = slot_class_fixture(activation.context, None, "MissingUntilLater", &[]);
        activation.avm2().stage_domain().export_class(late.name(), late, activation.gc());
        let value = receiver(activation.context, late, false);
        object.set_slot(7, value.into(), &mut activation).unwrap();
        assert!(matches!(object.get_slot(7), Value::Object(obj) if Object::ptr_eq(obj, value.into())));
    });
}

#[test]
fn low_level_incompatible_writes_keep_exact_variants_and_all_other_slots() {
    let player = PlayerBuilder::new().build();
    player
        .lock()
        .unwrap()
        .mutate_with_update_context(|context| {
            let class = slot_class_fixture(
                context,
                None,
                "NativeWrites",
                &[Some("uint"), Some("Number"), Some("String"), Some("int")],
            );
            let object = receiver(context, class, false);
            let nan = f64::from_bits(0x7ff8_0000_0000_0017);
            object.set_slot_no_coerce(1, Value::Number(nan), context.gc());
            object.set_slot_no_coerce(3, Value::Integer(i32::MIN), context.gc());
            // A Number-valued zero written without coercion must stay Number zero,
            // rather than becoming uint's normal Integer zero representation.
            object.set_slot_no_coerce(0, Value::Number(-0.0), context.gc());
            assert_eq!(
                object.gc_base().storage_stats().slot_bytes,
                4 * std::mem::size_of::<Value<'_>>()
            );
            assert!(
                matches!(object.get_slot(0), Value::Number(n) if n.to_bits() == (-0.0f64).to_bits())
            );
            assert!(matches!(object.get_slot(1), Value::Number(n) if n.to_bits() == nan.to_bits()));
            assert!(matches!(object.get_slot(3), Value::Integer(i32::MIN)));
            object.set_slot_no_coerce(2, Value::Undefined, context.gc());
            assert!(matches!(object.get_slot(2), Value::Undefined));
        });
}

#[test]
fn packed_strings_references_and_clones_survive_gc_then_release_children() {
    let player = PlayerBuilder::new().build();
    let mut player = player.lock().unwrap();
    let (original, cloned, weak) = player.mutate_with_update_context(|context| {
        let class = slot_class_fixture(
            context,
            None,
            "GcSlots",
            &[Some("int"), Some("String"), None],
        );
        let object = receiver(context, class, false);
        let child = ScriptObject::new_object(context);
        let text = AvmString::new_utf8(context.gc(), "a non-interned slot-only string");
        object.set_slot_no_coerce(1, text.into(), context.gc());
        object.set_slot_no_coerce(2, child.into(), context.gc());
        let cloned = ScriptObject(Gc::new(context.gc(), (*object.gc_base()).clone()));
        let weak: WeakReceiver = context.dynamic_root.stash(
            context.gc(),
            Gc::new(context.gc(), Gc::downgrade(child.gc_base())),
        );
        (
            ScriptObjectHandle::stash(context, object),
            ScriptObjectHandle::stash(context, cloned),
            weak,
        )
    });
    player.gc_arena.borrow_mut().finish_cycle();
    drop(original);
    player.gc_arena.borrow_mut().finish_cycle();
    player.mutate_with_update_context(|context| {
        let object = cloned.fetch(context);
        assert!(
            matches!(object.get_slot(1), Value::String(s) if s == *b"a non-interned slot-only string")
        );
        assert!(
            context
                .dynamic_root
                .fetch(&weak)
                .upgrade(context.gc())
                .is_some()
        );
        object.set_slot_no_coerce(1, Value::Null, context.gc());
        object.set_slot_no_coerce(2, Value::Null, context.gc());
    });
    player.gc_arena.borrow_mut().finish_cycle();
    player.mutate_with_update_context(|context| {
        assert!(context.dynamic_root.fetch(&weak).is_dropped())
    });
}

#[test]
fn incremental_gc_barrier_covers_compact_string_write_and_boxed_promotion() {
    let player = PlayerBuilder::new().build();
    let mut player = player.lock().unwrap();
    let root = player.mutate_with_update_context(|context| {
        let class = slot_class_fixture(
            context,
            None,
            "BarrierSlots",
            &[Some("int"), Some("String")],
        );
        let object = receiver(context, class, false);
        ScriptObjectHandle::stash(context, object)
    });
    player.gc_arena.borrow_mut().finish_marking();
    let weak: WeakReceiver = player.mutate_with_update_context(|context| {
        let object = root.fetch(context);
        let text = AvmString::new_utf8(context.gc(), "written after the receiver was marked");
        object.set_slot_no_coerce(1, text.into(), context.gc());
        let child = ScriptObject::new_object(context);
        object.set_slot_no_coerce(0, child.into(), context.gc()); // fallback adopts a GC pointer
        context.dynamic_root.stash(
            context.gc(),
            Gc::new(context.gc(), Gc::downgrade(child.gc_base())),
        )
    });
    player.gc_arena.borrow_mut().finish_cycle();
    player.mutate_with_update_context(|context| {
        assert!(context.dynamic_root.fetch(&weak).upgrade(context.gc()).is_some());
        assert!(matches!(root.fetch(context).get_slot(1), Value::String(s) if s == *b"written after the receiver was marked"));
    });
    drop(root);
    player.gc_arena.borrow_mut().finish_cycle();
    player.mutate_with_update_context(|context| {
        assert!(context.dynamic_root.fetch(&weak).is_dropped())
    });
}

#[test]
fn inherited_slots_and_vtable_replacement_preserve_uncoerced_contents() {
    let player = PlayerBuilder::new().build();
    player
        .lock()
        .unwrap()
        .mutate_with_update_context(|context| {
            let parent =
                slot_class_fixture(context, None, "SlotParent", &[Some("int"), Some("String")]);
            let child = slot_class_fixture(
                context,
                Some(parent),
                "SlotChild",
                &[Some("Boolean"), Some("Number")],
            );
            let object = receiver(context, child, false);
            assert_eq!(child.vtable().slot_count(), 4);
            object.set_slot_no_coerce(0, Value::Integer(111), context.gc());
            object.set_slot_no_coerce(
                1,
                AvmString::new_utf8(context.gc(), "inherited").into(),
                context.gc(),
            );
            object.set_slot_no_coerce(2, Value::Bool(true), context.gc());
            let replacement = slot_class_fixture(
                context,
                None,
                "DifferentLayout",
                &[Some("Number"), Some("Boolean"), Some("int"), None],
            );
            ScriptObjectWrapper(object.gc_base()).set_vtable(context.gc(), replacement.vtable());
            assert!(matches!(object.get_slot(0), Value::Integer(111)));
            assert!(matches!(object.get_slot(1), Value::String(s) if s == *b"inherited"));
            assert!(matches!(object.get_slot(2), Value::Bool(true)));
            assert!(matches!(object.get_slot(3), Value::Number(n) if n.is_nan()));
        });
}

#[test]
#[ignore = "measures boxed and compact slot payloads/full GC on a fixed synthetic live heap"]
fn compare_native_slot_payloads_and_full_gc() {
    const OBJECTS: usize = 20_000;
    const CYCLES_PER_SAMPLE: usize = 32;
    for boxed in [true, false, true, false] {
        let player = PlayerBuilder::new().build();
        let mut player = player.lock().unwrap();
        let (roots, bytes, scans) = player.mutate_with_update_context(|context| {
            let mut kinds = vec![Some("int"); 16];
            kinds.extend(vec![Some("Number"); 16]);
            kinds.extend([Some("String"), None]);
            let class = slot_class_fixture(context, None, "BenchmarkSlots", &kinds);
            let mut roots = Vec::with_capacity(OBJECTS);
            let mut bytes = 0;
            let mut scans = 0;
            for _ in 0..OBJECTS {
                let object = receiver(context, class, boxed);
                let stats = object.gc_base().storage_stats();
                bytes += stats.slot_bytes;
                scans += stats.slot_gc_scan_entries;
                roots.push(ScriptObjectHandle::stash(context, object));
            }
            (roots, bytes, scans)
        });
        for _ in 0..3 {
            player.gc_arena.borrow_mut().finish_cycle();
        }
        let mut timings = Vec::new();
        for _ in 0..9 {
            let start = Instant::now();
            for _ in 0..CYCLES_PER_SAMPLE {
                player.gc_arena.borrow_mut().finish_cycle();
            }
            timings.push(start.elapsed().as_secs_f64() * 1000.0 / CYCLES_PER_SAMPLE as f64);
        }
        timings.sort_by(f64::total_cmp);
        println!(
            "SLOTBENCH boxed={boxed} objects={OBJECTS} slots={} payload_bytes={bytes} scan_entries={scans} cycles_per_sample={CYCLES_PER_SAMPLE} full_gc_median_ms={:.3} full_gc_min_ms={:.3}",
            OBJECTS * 34,
            timings[4],
            timings[0]
        );
        drop(roots);
    }
}
