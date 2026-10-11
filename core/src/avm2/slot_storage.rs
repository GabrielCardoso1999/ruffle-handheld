//! Native slot widths and precise tracing, following avmplus's SST/offset model.
//! Layouts are immutable and owned by the vtable. No type is resolved or coerced
//! here. Unexpected low-level writes promote that receiver to boxed Values.
use super::property::PropertyClass;
use super::value::Value;
use super::vtable::{SlotInfo, VTable};
use crate::string::AvmString;
use gc_arena::barrier::Write;
use gc_arena::collect::Trace;
use std::cell::UnsafeCell;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::mem::{MaybeUninit, align_of, size_of};
use std::rc::{Rc, Weak};

const WORD: usize = size_of::<u64>();
const VALUE: usize = size_of::<Value<'static>>();
#[cfg(target_pointer_width = "64")]
const _: () = assert!(align_of::<Value<'static>>() <= align_of::<u64>());
#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<Option<AvmString<'static>>>() == WORD);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub(super) enum SlotKind {
    Value,
    Int,
    Uint,
    Bool,
    Number,
    String,
}

/// Low three bits hold the storage kind, remaining bits the byte offset.
#[derive(Clone, Copy, Default, Eq, PartialEq, Hash)]
pub(super) struct SlotEncoding(usize);

#[derive(Eq, PartialEq, Hash)]
pub(super) struct SlotLayout {
    pub bytes: usize,
    pub slots: Box<[SlotEncoding]>,
    pub traced: Box<[SlotEncoding]>,
}

impl SlotLayout {
    pub fn heap_bytes(&self) -> usize {
        size_of::<Self>()
            + 2 * size_of::<usize>()
            + std::mem::size_of_val(&*self.slots)
            + std::mem::size_of_val(&*self.traced)
    }
}

const MAX_LAYOUTS: usize = 256;

/// Layouts contain only byte offsets/kinds, so unrelated classes may share them.
/// Weak entries preserve neither slot arrays nor GC objects. Hash collisions
/// always compare the entire layout; eviction changes reuse only.
#[derive(Default)]
pub(super) struct LayoutCache {
    entries: Vec<(u64, Weak<SlotLayout>)>,
    eviction: usize,
    hits: usize,
    misses: usize,
}

impl LayoutCache {
    pub fn intern(&mut self, layout: Rc<SlotLayout>) -> Rc<SlotLayout> {
        let mut hash = fnv::FnvHasher::default();
        layout.hash(&mut hash);
        self.intern_key(layout, hash.finish())
    }

    fn intern_key(&mut self, layout: Rc<SlotLayout>, key: u64) -> Rc<SlotLayout> {
        if let Ok(index) = self.entries.binary_search_by_key(&key, |entry| entry.0) {
            if let Some(existing) = self.entries[index].1.upgrade() {
                if *existing == *layout {
                    self.hits += 1;
                    return existing;
                }
            }
        }
        self.misses += 1;
        self.entries.retain(|entry| entry.1.strong_count() != 0);
        match self.entries.binary_search_by_key(&key, |entry| entry.0) {
            Ok(index) => self.entries[index].1 = Rc::downgrade(&layout),
            Err(_) => {
                if self.entries.len() == MAX_LAYOUTS {
                    self.entries.remove(self.eviction % MAX_LAYOUTS);
                    self.eviction = (self.eviction + 1) % MAX_LAYOUTS;
                }
                let index = self
                    .entries
                    .binary_search_by_key(&key, |entry| entry.0)
                    .unwrap_err();
                self.entries.insert(index, (key, Rc::downgrade(&layout)));
            }
        }
        layout
    }

    pub fn report(&self) {
        // A dead Weak still retains the complete RcInner allocation, although
        // its SlotLayout's arrays have already been dropped.
        let dead = self
            .entries
            .iter()
            .filter(|entry| entry.1.strong_count() == 0)
            .count();
        let bytes = size_of::<Self>()
            + size_of::<Option<Box<Self>>>()
            + self.entries.capacity() * size_of::<(u64, Weak<SlotLayout>)>()
            + dead * (size_of::<SlotLayout>() + 2 * size_of::<usize>());
        eprintln!(
            "AVM2SLOTCACHE entries={} capacity={} hits={} misses={} metadata_KiB={:.3}",
            self.entries.len(),
            self.entries.capacity(),
            self.hits,
            self.misses,
            bytes as f64 / 1024.0
        );
    }
}

#[cfg(test)]
mod layout_cache_tests {
    use super::*;

    fn layout(offset: usize, kind: SlotKind) -> Rc<SlotLayout> {
        Rc::new(SlotLayout {
            bytes: offset + WORD,
            slots: vec![SlotEncoding::new(offset, kind)].into_boxed_slice(),
            traced: Box::new([]),
        })
    }

    #[test]
    fn equal_layouts_share_but_hash_collisions_never_alias_different_cells() {
        let mut cache = LayoutCache::default();
        let first = cache.intern(layout(0, SlotKind::Int));
        let repeated = cache.intern(layout(0, SlotKind::Int));
        assert!(Rc::ptr_eq(&first, &repeated));
        let int = cache.intern_key(layout(0, SlotKind::Int), 1);
        let boolean = cache.intern_key(layout(0, SlotKind::Bool), 1);
        assert!(!Rc::ptr_eq(&int, &boolean));
        assert_eq!(int.slots[0].kind(), SlotKind::Int);
        assert_eq!(boolean.slots[0].kind(), SlotKind::Bool);
    }

    #[test]
    fn layout_cache_is_bounded_weak_and_releases_dead_entries_on_miss() {
        let mut cache = LayoutCache::default();
        let layouts: Vec<_> = (0..MAX_LAYOUTS + 20)
            .map(|i| cache.intern_key(layout(i * WORD, SlotKind::Int), i as u64))
            .collect();
        assert_eq!(cache.entries.len(), MAX_LAYOUTS);
        assert!(cache.entries.capacity() <= MAX_LAYOUTS);
        assert!(
            cache
                .entries
                .iter()
                .all(|entry| entry.1.upgrade().is_some())
        );
        drop(layouts);
        assert!(
            cache
                .entries
                .iter()
                .all(|entry| entry.1.upgrade().is_none())
        );
        let kept = cache.intern(layout(0, SlotKind::Bool));
        assert_eq!(cache.entries.len(), 1);
        assert!(Rc::ptr_eq(&kept, &cache.entries[0].1.upgrade().unwrap()));
    }
}

impl SlotEncoding {
    pub(super) fn new(offset: usize, kind: SlotKind) -> Self {
        Self(offset.checked_mul(8).expect("Slot layout too large") | kind as usize)
    }
    pub(super) fn offset(self) -> usize {
        self.0 >> 3
    }
    pub(super) fn kind(self) -> SlotKind {
        match self.0 & 7 {
            0 => SlotKind::Value,
            1 => SlotKind::Int,
            2 => SlotKind::Uint,
            3 => SlotKind::Bool,
            4 => SlotKind::Number,
            5 => SlotKind::String,
            _ => unreachable!(),
        }
    }
    pub(super) fn width(self) -> usize {
        match self.kind() {
            SlotKind::Value => VALUE,
            SlotKind::Int | SlotKind::Uint | SlotKind::Bool => 4,
            SlotKind::Number | SlotKind::String => WORD,
        }
    }
    pub(super) fn traced(self) -> bool {
        matches!(self.kind(), SlotKind::Value | SlotKind::String)
    }
    pub(super) fn for_class(
        class: PropertyClass<'_>,
        default: Value<'_>,
        enabled: bool,
    ) -> SlotKind {
        let class = match class {
            PropertyClass::Class(class) => Some(class),
            // Only inspect existing class definitions. Parameterized types stay
            // boxed; looking them up normally can instantiate another class.
            PropertyClass::Name(name, domain) if name.param().is_none() => domain.peek_class(&name),
            _ => None,
        };
        let kind = if !enabled {
            SlotKind::Value
        } else if let Some(class) = class {
            if class.is_builtin_int() {
                SlotKind::Int
            } else if class.is_builtin_uint() {
                SlotKind::Uint
            } else if class.is_builtin_boolean() {
                SlotKind::Bool
            } else if class.is_builtin_number() {
                SlotKind::Number
            } else if class.is_builtin_string() {
                SlotKind::String
            } else {
                SlotKind::Value
            }
        } else {
            SlotKind::Value
        };
        if accepts(kind, default) {
            kind
        } else {
            SlotKind::Value
        }
    }
}

fn accepts(kind: SlotKind, value: Value<'_>) -> bool {
    match (kind, value) {
        (SlotKind::Value, _)
        | (SlotKind::Int, Value::Integer(_))
        | (SlotKind::Bool, Value::Bool(_))
        | (SlotKind::Number, Value::Number(_))
        | (SlotKind::String, Value::Null | Value::String(_)) => true,
        // Keep the exact Value variant returned by Ruffle's uint conversion.
        (SlotKind::Uint, Value::Integer(i)) => (0..1 << 28).contains(&i),
        (SlotKind::Uint, Value::Number(n)) => {
            n >= (1u32 << 28) as f64 && n <= u32::MAX as f64 && n.fract() == 0.0
        }
        _ => false,
    }
}

/// Same two-word header as the old Box<[Lock<Value>]>; no per-object layout
/// allocation. The opaque buffer is traced ONLY by its ScriptObjectData owner.
///
/// Invariant: data uses the owner's immutable vtable layout, unless its byte
/// length is slot_count * sizeof(Value), which denotes a fully boxed fallback.
/// Vtable changes must remap the buffer before publishing the new vtable.
#[cfg(target_pointer_width = "64")]
pub(super) struct SlotStorage<'gc> {
    data: UnsafeCell<Box<[MaybeUninit<u64>]>>,
    _brand: PhantomData<Value<'gc>>,
}

#[cfg(target_pointer_width = "64")]
impl Clone for SlotStorage<'_> {
    fn clone(&self) -> Self {
        // SAFETY: no buffer reference escapes any method, and copying raw
        // MaybeUninit bytes preserves GC-pointer provenance and padding.
        let source = unsafe { &*self.data.get() };
        let mut data = Box::<[u64]>::new_uninit_slice(source.len());
        unsafe {
            std::ptr::copy_nonoverlapping(source.as_ptr(), data.as_mut_ptr(), source.len());
        }
        Self {
            data: UnsafeCell::new(data),
            _brand: PhantomData,
        }
    }
}

#[cfg(target_pointer_width = "64")]
impl<'gc> SlotStorage<'gc> {
    pub(super) fn new(vtable: VTable<'gc>) -> Self {
        let result = Self {
            data: UnsafeCell::new(Box::<[u64]>::new_uninit_slice(
                vtable.slot_storage_bytes() / WORD,
            )),
            _brand: PhantomData,
        };
        for (id, info) in vtable.slot_table().iter().enumerate() {
            // SAFETY: this exclusively owned buffer was allocated for vtable.
            unsafe {
                result.write(vtable, id, info.default_value);
            }
        }
        result
    }

    #[cfg(test)]
    pub(super) fn new_boxed(vtable: VTable<'gc>) -> Self {
        let mut data = Box::<[u64]>::new_uninit_slice(vtable.slot_count() * VALUE / WORD);
        for (id, info) in vtable.slot_table().iter().enumerate() {
            unsafe {
                data.as_mut_ptr()
                    .cast::<Value<'gc>>()
                    .add(id)
                    .write(info.default_value);
            }
        }
        Self {
            data: UnsafeCell::new(data),
            _brand: PhantomData,
        }
    }

    pub(super) fn bytes(&self) -> usize {
        // SAFETY: reads don't invoke user code or retain a borrow of the buffer.
        unsafe { (&*self.data.get()).len() * WORD }
    }
    pub(super) fn boxed(&self, vtable: VTable<'gc>) -> bool {
        self.bytes() == vtable.slot_count() * VALUE
    }
    pub(super) fn trace_entries(&self, vtable: VTable<'gc>) -> usize {
        if self.boxed(vtable) {
            vtable.slot_count()
        } else {
            vtable.slot_trace_table().len()
        }
    }
    fn encoding(&self, vtable: VTable<'gc>, id: usize) -> SlotEncoding {
        assert!(id < vtable.slot_count(), "Slot index out of bounds");
        if self.boxed(vtable) {
            SlotEncoding::new(id * VALUE, SlotKind::Value)
        } else {
            vtable.slot_encoding(id)
        }
    }
    unsafe fn pointer(&self, encoding: SlotEncoding) -> *mut u8 {
        // All offsets/widths were bounds-checked at vtable construction.
        let data = unsafe { &mut *self.data.get() };
        debug_assert!(encoding.offset() + encoding.width() <= data.len() * WORD);
        unsafe { data.as_mut_ptr().cast::<u8>().add(encoding.offset()) }
    }

    /// SAFETY: vtable must be the layout with which this buffer was constructed.
    pub(super) unsafe fn get(&self, vtable: VTable<'gc>, id: usize) -> Value<'gc> {
        unsafe { self.read(self.encoding(vtable, id)) }
    }
    unsafe fn read(&self, encoding: SlotEncoding) -> Value<'gc> {
        let p = unsafe { self.pointer(encoding) };
        unsafe {
            match encoding.kind() {
                SlotKind::Value => p.cast::<Value<'gc>>().read(),
                SlotKind::Int => Value::Integer(p.cast::<i32>().read()),
                SlotKind::Uint => Value::from(p.cast::<u32>().read()),
                SlotKind::Bool => Value::Bool(p.cast::<u32>().read() != 0),
                SlotKind::Number => Value::Number(p.cast::<f64>().read()),
                SlotKind::String => p
                    .cast::<Option<AvmString<'gc>>>()
                    .read()
                    .map_or(Value::Null, Value::String),
            }
        }
    }
    unsafe fn write(&self, vtable: VTable<'gc>, id: usize, value: Value<'gc>) {
        let encoding = self.encoding(vtable, id);
        debug_assert!(accepts(encoding.kind(), value));
        let p = unsafe { self.pointer(encoding) };
        unsafe {
            match (encoding.kind(), value) {
                (SlotKind::Value, value) => p.cast::<Value<'gc>>().write(value),
                (SlotKind::Int, Value::Integer(i)) => p.cast::<i32>().write(i),
                (SlotKind::Uint, Value::Integer(i)) => p.cast::<u32>().write(i as u32),
                (SlotKind::Uint, Value::Number(n)) => p.cast::<u32>().write(n as u32),
                (SlotKind::Bool, Value::Bool(b)) => p.cast::<u32>().write(u32::from(b)),
                (SlotKind::Number, Value::Number(n)) => p.cast::<f64>().write(n),
                (SlotKind::String, Value::String(s)) => {
                    p.cast::<Option<AvmString<'gc>>>().write(Some(s))
                }
                (SlotKind::String, Value::Null) => p.cast::<Option<AvmString<'gc>>>().write(None),
                _ => unreachable!("Incompatible compact slot write"),
            }
        }
    }

    /// Write is required, even for primitive writes: a fallback can adopt GC
    /// pointers. No callback/collection occurs during buffer replacement.
    pub(super) fn set(this: &Write<Self>, vtable: VTable<'gc>, id: usize, value: Value<'gc>) {
        let encoding = this.encoding(vtable, id);
        if !accepts(encoding.kind(), value) {
            let mut data = Box::<[u64]>::new_uninit_slice(vtable.slot_count() * VALUE / WORD);
            for i in 0..vtable.slot_count() {
                unsafe {
                    data.as_mut_ptr()
                        .cast::<Value<'gc>>()
                        .add(i)
                        .write(this.get(vtable, i));
                }
            }
            // SAFETY: Write invoked the enclosing receiver's GC write barrier;
            // no borrowed buffer data or untraced GC references escape.
            unsafe {
                *this.data.get() = data;
            }
        }
        unsafe {
            this.write(vtable, id, value);
        }
    }

    pub(super) fn remap(this: &Write<Self>, old: VTable<'gc>, new: VTable<'gc>) {
        assert_eq!(old.slot_count(), new.slot_count());
        // A boxed receiver also works with every layout for the same slot count.
        if old == new || this.boxed(old) {
            return;
        }
        let mut data = Box::<[u64]>::new_uninit_slice(old.slot_count() * VALUE / WORD);
        for i in 0..old.slot_count() {
            unsafe {
                data.as_mut_ptr()
                    .cast::<Value<'gc>>()
                    .add(i)
                    .write(this.get(old, i));
            }
        }
        // Keep a boxed fallback rather than mutating a published vtable layout.
        unsafe {
            *this.data.get() = data;
        }
    }

    /// SAFETY: called only from the owning ScriptObjectData with its vtable.
    pub(super) unsafe fn trace<C: Trace<'gc>>(&self, vtable: VTable<'gc>, cc: &mut C) {
        if self.boxed(vtable) {
            // Match the old uniform Value scan: one contiguous pointer, no
            // per-slot vtable lookup in the boxed baseline/fallback.
            let data = unsafe { &*self.data.get() };
            let values = data.as_ptr().cast::<Value<'gc>>();
            for i in 0..vtable.slot_count() {
                cc.trace(&unsafe { values.add(i).read() });
            }
        } else {
            for encoding in vtable.slot_trace_table() {
                cc.trace(&unsafe { self.read(*encoding) });
            }
        }
    }
}

#[cfg(all(test, target_pointer_width = "64"))]
mod raw_memory_tests {
    use super::*;

    // Bypasses Player/WStr bootstrap so Miri can check pointer provenance,
    // alignment and uninitialized padding with its default aliasing rules.
    #[test]
    fn mixed_raw_cells_and_clone_keep_pointer_provenance() {
        let arena = gc_arena::Arena::<gc_arena::Rootable![AvmString<'_>]>::new(|mc| {
            AvmString::new_utf8(mc, "slot-only allocation")
        });
        arena.mutate(|_, text| {
            let storage = SlotStorage {
                data: UnsafeCell::new(Box::<[u64]>::new_uninit_slice(6)),
                _brand: PhantomData,
            };
            let integer = SlotEncoding::new(0, SlotKind::Int);
            let boolean = SlotEncoding::new(4, SlotKind::Bool);
            let number = SlotEncoding::new(8, SlotKind::Number);
            let string = SlotEncoding::new(16, SlotKind::String);
            let value = SlotEncoding::new(24, SlotKind::Value);
            // The last word stays uninitialized and is cloned as opaque bytes.
            unsafe {
                storage.pointer(integer).cast::<i32>().write(i32::MIN);
                storage.pointer(boolean).cast::<u32>().write(1);
                storage.pointer(number).cast::<f64>().write(-0.0);
                storage.pointer(string).cast::<Option<AvmString<'_>>>().write(Some(*text));
                storage.pointer(value).cast::<Value<'_>>().write(Value::String(*text));
            }
            let cloned = storage.clone();
            drop(storage);
            unsafe {
                assert!(matches!(cloned.read(integer), Value::Integer(i32::MIN)));
                assert!(matches!(cloned.read(boolean), Value::Bool(true)));
                assert!(matches!(cloned.read(number), Value::Number(n) if n.to_bits() == (-0.0f64).to_bits()));
                for encoding in [string, value] {
                    assert!(matches!(cloned.read(encoding), Value::String(s) if AvmString::ptr_eq(&s, text)));
                }
                cloned.pointer(string).cast::<Option<AvmString<'_>>>().write(None);
                assert!(matches!(cloned.read(string), Value::Null));
            }
        });
    }
}

pub(super) fn build_layout(slots: &[SlotInfo<'_>]) -> Option<Rc<SlotLayout>> {
    let enabled = cfg!(target_pointer_width = "64")
        && std::env::var_os("TRIMUI_DISABLE_TYPED_SLOTS").is_none();
    if !enabled {
        return None;
    }
    let mut bytes = 0usize;
    let mut encodings = Vec::with_capacity(slots.len());
    let mut traced = Vec::new();
    for info in slots {
        let kind = SlotEncoding::for_class(info.property_class(), info.default_value, enabled);
        let alignment = match kind {
            SlotKind::Int | SlotKind::Uint | SlotKind::Bool => 4,
            _ => WORD,
        };
        bytes = bytes.next_multiple_of(alignment);
        let storage = SlotEncoding::new(bytes, kind);
        encodings.push(storage);
        bytes = bytes
            .checked_add(storage.width())
            .expect("Slot layout too large");
        if storage.traced() {
            traced.push(storage);
        }
    }
    let bytes = bytes.next_multiple_of(WORD);
    if bytes == slots.len() * VALUE {
        None
    } else {
        Some(Rc::new(SlotLayout {
            bytes,
            slots: encodings.into_boxed_slice(),
            traced: traced.into_boxed_slice(),
        }))
    }
}

// Other targets keep the original safe boxed representation. In particular a
// 32-bit Value may be 12 bytes and cannot use the 64-bit buffer-size sentinel.
#[cfg(not(target_pointer_width = "64"))]
#[derive(Clone)]
pub(super) struct SlotStorage<'gc>(Box<[gc_arena::lock::Lock<Value<'gc>>]>);

#[cfg(not(target_pointer_width = "64"))]
impl<'gc> SlotStorage<'gc> {
    pub(super) fn new(vtable: VTable<'gc>) -> Self {
        Self(
            vtable
                .slot_table()
                .iter()
                .map(|s| gc_arena::lock::Lock::new(s.default_value))
                .collect(),
        )
    }
    #[cfg(test)]
    pub(super) fn new_boxed(vtable: VTable<'gc>) -> Self {
        Self::new(vtable)
    }
    pub(super) fn bytes(&self) -> usize {
        std::mem::size_of_val(&*self.0)
    }
    pub(super) fn boxed(&self, _: VTable<'gc>) -> bool {
        true
    }
    pub(super) fn trace_entries(&self, _: VTable<'gc>) -> usize {
        self.0.len()
    }
    pub(super) unsafe fn get(&self, _: VTable<'gc>, id: usize) -> Value<'gc> {
        self.0[id].get()
    }
    pub(super) fn set(this: &Write<Self>, _: VTable<'gc>, id: usize, value: Value<'gc>) {
        // SAFETY: Write has invoked the owner's barrier.
        unsafe {
            this.0[id].as_cell().set(value);
        }
    }
    pub(super) fn remap(_: &Write<Self>, old: VTable<'gc>, new: VTable<'gc>) {
        assert_eq!(old.slot_count(), new.slot_count());
    }
    pub(super) unsafe fn trace<C: Trace<'gc>>(&self, _: VTable<'gc>, cc: &mut C) {
        for value in &self.0 {
            cc.trace(&value.get());
        }
    }
}
