use super::*;
use crate::avm2::method::MethodKind;
use crate::backend::log::LogBackend;
use crate::loader::LoadBehavior;
use crate::player::PlayerBuilder;
use crate::tag_utils::SwfMovie;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

impl Plan {
    pub(in crate::avm2) fn record_call(&self) {
        self.calls.set(self.calls.get() + 1);
    }
    pub(in crate::avm2) fn record_fast_call(&self) {
        self.fast_calls.set(self.fast_calls.get() + 1);
        self.record_call();
    }
}

struct Trace(Rc<RefCell<Vec<String>>>);
impl LogBackend for Trace {
    fn avm_trace(&self, text: &str) {
        self.0.borrow_mut().push(text.to_owned());
    }
    fn avm_warning(&self, _: &str) {}
}

#[test]
fn relocation_preserves_abi_and_rejects_aliasing_registers() {
    let p = Plan::bind(Kind::Support, 3, 6, 20, &[(4, 17), (5, 19), (4, 17)]).unwrap();
    assert_eq!(&*p.locals, &[0, 1, 2, 3, 17, 19]);
    for pairs in [
        &[(4, 2)][..],
        &[(4, 17), (5, 17)],
        &[(4, 17), (4, 18)],
        &[(4, 20)],
    ] {
        assert!(Plan::bind(Kind::Support, 3, 6, 20, pairs).is_none());
    }
}

/// Inputs stay outside Git. This executes supplied SWFs rather than treating
/// successful plan recognition as evidence of successful native execution.
#[test]
#[ignore = "requires user-supplied Box2D differential SWFs in AVM2_NATIVE_FIXTURES"]
#[cfg(not(any(feature = "avm_debug", feature = "tracy_avm")))]
fn supplied_library_traces_match_and_all_native_methods_execute() {
    let dir = std::env::var("AVM2_NATIVE_FIXTURES").unwrap();
    let mut hit_kinds = std::collections::HashSet::new();
    let mut fast_support_calls = 0;
    let files = std::env::var("AVM2_NATIVE_CASES").unwrap_or_else(|_| {
        "aot-test,distance-kernel-test,aot-physics,distance-kernel-physics".into()
    });
    for name in files.split(',') {
        let data = std::fs::read(format!("{dir}/{name}.swf")).unwrap();
        let mut traces = Vec::new();
        let mut checkpoints = Vec::new();
        for native in [false, true] {
            let trace = Rc::new(RefCell::new(Vec::new()));
            let movie = SwfMovie::from_data(&data, "file:///fixture.swf".into(), None).unwrap();
            let player = PlayerBuilder::new()
                .with_movie(movie)
                .with_autoplay(true)
                .with_load_behavior(LoadBehavior::Blocking)
                .with_max_execution_duration(Duration::from_secs(120))
                .with_log(Trace(trace.clone()))
                .build();
            let mut player = player.lock().unwrap();
            player.mutate_with_update_context(|context| {
                context.avm2.native_methods_enabled = native;
                context.avm2.native_extended_methods_enabled = true;
            });
            for _ in 0..3 {
                player.run_frame();
            }
            player.mutate_with_update_context(|context| {
                checkpoints.push(*context.actions_since_timeout_check)
            });
            assert!(
                trace
                    .borrow()
                    .last()
                    .is_some_and(|s| s.contains("FIXTURE_DONE")),
                "{name}"
            );
            if native {
                player.mutate_with_update_context(|context| {
                    let domain = context.avm2.stage_domain();
                    for (_, _, class) in domain.classes().iter() {
                        for class in [Some(*class), class.c_class()].into_iter().flatten() {
                            for method in class.traits().iter().filter_map(|t| t.as_method()) {
                                if let MethodKind::Bytecode { verified_info } = method.method_kind()
                                {
                                    if let Some(plan) =
                                        verified_info.get().and_then(|i| i.native.as_ref())
                                    {
                                        let mut changed =
                                            verified_info.get().unwrap().parsed_code.clone();
                                        if let Some(op) = changed
                                            .iter_mut()
                                            .find(|op| matches!(op, Op::PushDouble { .. }))
                                        {
                                            *op = Op::PushDouble { value: 123.75 };
                                            assert!(
                                                Plan::recognize(
                                                    &changed,
                                                    method.body().unwrap().num_locals,
                                                    true,
                                                )
                                                .is_none()
                                            );
                                        }
                                        if plan.calls.get() > 0 {
                                            hit_kinds.insert(format!("{:?}", plan.kind));
                                        }
                                        fast_support_calls += plan.fast_calls.get();
                                    }
                                }
                            }
                        }
                    }
                });
            }
            traces.push(trace.borrow().clone());
        }
        assert_eq!(traces[0].len(), traces[1].len(), "{name}");
        assert_eq!(
            checkpoints[0], checkpoints[1],
            "{name}: timeout checkpoint count"
        );
        for (line, (a, b)) in traces[0].iter().zip(&traces[1]).enumerate() {
            assert_eq!(a, b, "{name} line {line}");
        }
        println!("NATIVE_MATCH {name} lines={}", traces[0].len());
    }
    assert_eq!(hit_kinds.len(), 17, "{hit_kinds:?}");
    assert!(fast_support_calls > 0);
    println!("NATIVE_FAST_SUPPORT calls={fast_support_calls}");
    println!("NATIVE_EXECUTED {hit_kinds:?}");
}

#[test]
#[cfg(not(any(feature = "avm_debug", feature = "tracy_avm")))]
fn unused_argument_getter_keeps_cast_errors_user_coercions_and_timeout() {
    use crate::avm2::FunctionArgs;
    use crate::avm2::method::MethodAssociation;
    use crate::avm2::object::{
        ArrayObject, FunctionObject, ScriptObject, ScriptObjectData, TObject,
    };
    use crate::avm2::scope::ScopeChain;
    use crate::avm2::script::TranslationUnit;
    use crate::avm2::test_utils::{frame_marker_script, slot_class_fixture};
    use crate::string::AvmString;
    use gc_arena::Gc;
    use swf::avm2::types as abc;
    fn index<T>(i: u32) -> abc::Index<T> {
        abc::Index::new(i)
    }
    let player = PlayerBuilder::new().build();
    player
        .lock()
        .unwrap()
        .mutate_with_update_context(|context| {
            let class = slot_class_fixture(context, None, "ArgumentGetter", &[None]);
            let object = ScriptObject(Gc::new(
                context.gc(),
                ScriptObjectData::custom_new(class, None, class.vtable()),
            ));
            object.set_slot_no_coerce(0, Value::Integer(19), context.gc());
            let array = ArrayObject::empty(context);
            let coercible = ScriptObject::new_object(context);
            let value_of = frame_marker_script(context, 44, false);
            coercible.set_dynamic_property(
                AvmString::new_utf8(context.gc(), "valueOf"),
                value_of.into(),
                context.gc(),
            );
            let mut code = Vec::new();
            for op in [
                abc::Op::GetLocal { index: 0 },
                abc::Op::GetSlot { index: 1 },
                abc::Op::ReturnValue,
            ] {
                swf::avm2::write::Writer::new(&mut code)
                    .write_op(&op)
                    .unwrap();
            }
            let file = abc::AbcFile {
                major_version: 46,
                minor_version: 16,
                constant_pool: abc::ConstantPool {
                    ints: vec![],
                    uints: vec![],
                    doubles: vec![],
                    strings: vec![b"Array".to_vec(), b"Number".to_vec()],
                    namespaces: vec![abc::Namespace::Package(index(0))],
                    namespace_sets: vec![],
                    multinames: (1..=2)
                        .map(|i| abc::Multiname::QName {
                            namespace: index(1),
                            name: index(i),
                        })
                        .collect(),
                },
                methods: vec![abc::Method {
                    name: index(0),
                    return_type: index(0),
                    params: [1, 2, 2]
                        .map(|kind| abc::MethodParam {
                            name: None,
                            kind: index(kind),
                            default_value: None,
                        })
                        .to_vec(),
                    flags: abc::MethodFlags::empty(),
                    body: Some(index(0)),
                }],
                method_bodies: vec![abc::MethodBody {
                    method: index(0),
                    max_stack: 1,
                    num_locals: 4,
                    init_scope_depth: 0,
                    max_scope_depth: 0,
                    code,
                    exceptions: vec![],
                    traits: vec![],
                }],
                metadata: vec![],
                instances: vec![],
                classes: vec![],
                scripts: vec![],
            };
            let mut a = Activation::from_nothing(context);
            let domain = a.avm2().stage_domain();
            let unit =
                TranslationUnit::from_abc(file, domain, None, a.caller_movie_or_root(), a.gc());
            let method = unit.load_method(index(0), false, &mut a).unwrap();
            method
                .associate(&mut a, MethodAssociation::classbound(class, false))
                .unwrap();
            let function =
                FunctionObject::from_method(a.context, method, ScopeChain::new(domain), None, None);
            let valid = [array.into(), Value::Number(0.0), Value::Number(-0.0)];
            assert_eq!(
                function
                    .call(&mut a, object.into(), FunctionArgs::from_slice(&valid))
                    .unwrap(),
                Value::Integer(19)
            );
            let info = method.get_verified_info();
            assert_eq!(info.parsed_code.len(), 3);
            assert_eq!(
                fast::try_call(
                    method,
                    info,
                    object.into(),
                    FunctionArgs::from_slice(&valid),
                    &mut a
                )
                .unwrap()
                .unwrap(),
                Value::Integer(19)
            );
            let invalid = [Value::Bool(true), valid[1], valid[2]];
            assert!(
                fast::try_call(
                    method,
                    info,
                    object.into(),
                    FunctionArgs::from_slice(&invalid),
                    &mut a
                )
                .is_none()
            );
            assert!(
                function
                    .call(&mut a, object.into(), FunctionArgs::from_slice(&invalid))
                    .is_err()
            );
            let scripted = [valid[0], coercible.into(), valid[2]];
            assert!(
                fast::try_call(
                    method,
                    info,
                    object.into(),
                    FunctionArgs::from_slice(&scripted),
                    &mut a
                )
                .is_none()
            );
            function
                .call(&mut a, object.into(), FunctionArgs::from_slice(&scripted))
                .unwrap();
            assert_eq!(
                coercible.get_dynamic_property(AvmString::new_utf8(a.gc(), "marker")),
                Some(Value::Integer(44))
            );
            object.set_slot_no_coerce(0, coercible.into(), a.gc());
            assert_eq!(
                function
                    .call(&mut a, object.into(), FunctionArgs::from_slice(&valid))
                    .unwrap(),
                Value::from(coercible)
            );
            *a.context.max_execution_duration = Duration::ZERO;
            *a.context.actions_since_timeout_check = 9999;
            assert!(
                function
                    .call(&mut a, object.into(), FunctionArgs::from_slice(&valid))
                    .is_err()
            );
            assert_eq!(*a.context.actions_since_timeout_check, 0);
            assert!(a.avm2().call_stack().borrow().is_empty());
        });
}

/// Developer-only IR export. Names select diagnostic output, never execution.
#[cfg(feature = "avm2_native_diagnostics")]
#[test]
#[ignore = "requires AVM2_NATIVE_AUDIT_SWF and TRIMUI_NATIVE_AUDIT_DIR"]
fn export_supplied_library_ir() {
    use crate::avm2::{Activation, TObject, method::MethodAssociation};
    let path = std::env::var("AVM2_NATIVE_AUDIT_SWF").unwrap();
    let data = std::fs::read(path).unwrap();
    let movie = SwfMovie::from_data(&data, "file:///audit.swf".into(), None).unwrap();
    let player = PlayerBuilder::new()
        .with_movie(movie)
        .with_autoplay(true)
        .with_max_execution_duration(Duration::from_secs(120))
        .build();
    let mut player = player.lock().unwrap();
    for _ in 0..3 {
        player.run_frame();
    }
    player.mutate_with_update_context(|context| {
        let domain = context.avm2.stage_domain();
        let classes: Vec<_> = domain.classes().iter().map(|(_, _, c)| *c).collect();
        for class in classes {
            if !class
                .name()
                .to_qualified_name_no_mc()
                .to_utf8_lossy()
                .starts_with("Box2D.")
            {
                continue;
            }
            let value = {
                let mut activation = Activation::from_nothing(context);
                domain
                    .get_defined_value(&mut activation, class.name())
                    .unwrap()
            };
            let object = value.as_object().unwrap();
            for (owner, table) in [
                (class, object.as_class_object().unwrap().instance_vtable()),
                (class.c_class().unwrap(), object.vtable()),
            ] {
                for id in 0..1024 {
                    let Some(full) = table.get_full_method(id) else {
                        break;
                    };
                    let method = full.method;
                    if !owner.traits().iter().any(|t| t.as_method() == Some(method)) {
                        continue;
                    }
                    let mut activation = Activation::from_nothing(context);
                    activation.set_outer(full.scope());
                    if method.method_association().is_none() {
                        method
                            .associate(&mut activation, MethodAssociation::classbound(owner, false))
                            .unwrap();
                    }
                    method.resolve_info(&mut activation).unwrap();
                    method.verify(&mut activation).unwrap();
                }
            }
        }
    });
}
