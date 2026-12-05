use super::*;
use crate::avm2::method::MethodAssociation;
use crate::avm2::object::{FunctionObject, ScriptObject, ScriptObjectData};
use crate::avm2::scope::ScopeChain;
use crate::avm2::script::TranslationUnit;
use crate::avm2::test_utils::{frame_marker_script, slot_class_fixture};
use crate::avm2::{Activation, FunctionArgs};
use crate::context::UpdateContext;
use crate::player::PlayerBuilder;
use crate::string::AvmString;
use gc_arena::Gc;
use std::time::Duration;
use swf::avm2::types as abc;

fn index<T>(value: u32) -> abc::Index<T> {
    abc::Index::new(value)
}

fn fixture<'gc>(context: &mut UpdateContext<'gc>) -> (ScriptObject<'gc>, Vec<FunctionObject<'gc>>) {
    let class = slot_class_fixture(context, None, "LeafFixture", &[None]);
    let receiver = ScriptObject(Gc::new(
        context.gc(),
        ScriptObjectData::custom_new(class, None, class.vtable()),
    ));
    let mut file = abc::AbcFile {
        major_version: 46,
        minor_version: 16,
        constant_pool: abc::ConstantPool {
            ints: vec![],
            uints: vec![],
            doubles: vec![],
            strings: vec![b"Boolean".to_vec()],
            namespaces: vec![abc::Namespace::Package(index(0))],
            namespace_sets: vec![],
            multinames: vec![abc::Multiname::QName {
                namespace: index(1),
                name: index(1),
            }],
        },
        methods: vec![],
        method_bodies: vec![],
        metadata: vec![],
        instances: vec![],
        classes: vec![],
        scripts: vec![],
    };
    // Getter, two mask predicates, coercing return, unused parameter, rest.
    for id in 0..6 {
        let mut ops = vec![
            abc::Op::GetLocal { index: 0 },
            abc::Op::GetSlot { index: 1 },
        ];
        if id == 1 || id == 2 {
            ops.extend([
                abc::Op::PushByte { value: 1 },
                abc::Op::BitAnd,
                abc::Op::PushByte {
                    value: (id - 1) as u8,
                },
                abc::Op::Equals,
            ]);
        }
        ops.push(abc::Op::ReturnValue);
        let mut code = Vec::new();
        let mut writer = swf::avm2::write::Writer::new(&mut code);
        for op in &ops {
            writer.write_op(op).unwrap();
        }
        file.methods.push(abc::Method {
            name: index(0),
            return_type: index(if id == 3 { 1 } else { 0 }),
            params: if id == 4 {
                vec![abc::MethodParam {
                    name: None,
                    kind: index(0),
                    default_value: None,
                }]
            } else {
                vec![]
            },
            flags: if id == 5 {
                abc::MethodFlags::NEED_REST
            } else {
                abc::MethodFlags::empty()
            },
            body: Some(index(id)),
        });
        file.method_bodies.push(abc::MethodBody {
            method: index(id),
            max_stack: 2,
            num_locals: if id >= 4 { 2 } else { 1 },
            init_scope_depth: 0,
            max_scope_depth: 0,
            code,
            exceptions: vec![],
            traits: vec![],
        });
    }
    let mut activation = Activation::from_nothing(context);
    let domain = activation.avm2().stage_domain();
    let unit = TranslationUnit::from_abc(
        file,
        domain,
        None,
        activation.caller_movie_or_root(),
        activation.gc(),
    );
    let functions = (0..6)
        .map(|id| {
            let method = unit.load_method(index(id), false, &mut activation).unwrap();
            method
                .associate(&mut activation, MethodAssociation::classbound(class, false))
                .unwrap();
            FunctionObject::from_method(
                activation.context,
                method,
                ScopeChain::new(domain),
                None,
                None,
            )
        })
        .collect();
    (receiver, functions)
}

#[test]
fn leaf_calls_match_full_execution_and_preserve_coercion_fallbacks() {
    let player = PlayerBuilder::new().build();
    player
        .lock()
        .unwrap()
        .mutate_with_update_context(|context| {
            let (object, functions) = fixture(context);
            let coercible = ScriptObject::new_object(context);
            let value_of = frame_marker_script(context, 41, false);
            coercible.set_dynamic_property(
                AvmString::new_utf8(context.gc(), "valueOf"),
                value_of.into(),
                context.gc(),
            );
            let mut activation = Activation::from_nothing(context);
            for (id, function) in functions.iter().enumerate() {
                object.set_slot_no_coerce(0, Value::Integer(0), activation.gc());
                let args = if id == 4 {
                    &[Value::Undefined][..]
                } else {
                    &[]
                };
                function
                    .call(
                        &mut activation,
                        object.into(),
                        FunctionArgs::from_slice(args),
                    )
                    .unwrap();
                let method = function.executable().as_method();
                assert_eq!(
                    try_call(method, method.get_verified_info(), object.into()).is_some(),
                    id < 3
                );
                let mut inputs: Vec<_> = (-128..128).map(Value::Integer).collect();
                inputs.extend([
                    Value::Number(-0.0),
                    Value::Number(f64::NAN),
                    Value::Number(f64::INFINITY),
                    Value::Number(4294967297.75),
                    Value::Number(-4294967297.75),
                    Value::Number(i32::MIN as f64),
                    Value::Number(u32::MAX as f64),
                    Value::Null,
                    Value::Undefined,
                    Value::Bool(true),
                    AvmString::new_utf8(activation.gc(), "3").into(),
                    coercible.into(),
                ]);
                for input in inputs {
                    object.set_slot_no_coerce(0, input, activation.gc());
                    activation.context.avm2.set_optimizer_enabled(false);
                    let expected = function
                        .call(
                            &mut activation,
                            object.into(),
                            FunctionArgs::from_slice(args),
                        )
                        .unwrap();
                    activation.context.avm2.set_optimizer_enabled(true);
                    let actual = function
                        .call(
                            &mut activation,
                            object.into(),
                            FunctionArgs::from_slice(args),
                        )
                        .unwrap();
                    match (actual, expected) {
                        (Value::Number(a), Value::Number(b)) => {
                            assert_eq!(a.to_bits(), b.to_bits())
                        }
                        (a, b) => assert_eq!(a, b),
                    }
                    if id == 1 || id == 2 {
                        assert_eq!(
                            try_call(method, method.get_verified_info(), object.into()).is_some(),
                            matches!(input, Value::Integer(_) | Value::Number(_))
                        );
                    }
                    assert!(activation.avm2().call_stack().borrow().is_empty());
                }
            }
            // The coercible slot value must have executed its own valueOf method.
            let marker = AvmString::new_utf8(activation.gc(), "marker");
            assert_eq!(
                coercible.get_dynamic_property(marker).unwrap(),
                Value::Integer(41)
            );
        });
}

#[test]
fn leaf_calls_keep_argument_errors_timeout_checkpoints_and_balanced_call_stack() {
    let player = PlayerBuilder::new().build();
    player
        .lock()
        .unwrap()
        .mutate_with_update_context(|context| {
            let (object, functions) = fixture(context);
            let mut activation = Activation::from_nothing(context);
            object.set_slot_no_coerce(0, Value::Integer(2), activation.gc());
            for function in &functions[..3] {
                function
                    .call(&mut activation, object.into(), FunctionArgs::empty())
                    .unwrap();
                *activation.context.actions_since_timeout_check = 0;
                function
                    .call(&mut activation, object.into(), FunctionArgs::empty())
                    .unwrap();
                assert_eq!(*activation.context.actions_since_timeout_check, 1);
                assert!(
                    function
                        .call(
                            &mut activation,
                            object.into(),
                            FunctionArgs::from_slice(&[Value::Integer(1)])
                        )
                        .is_err()
                );
                assert!(activation.avm2().call_stack().borrow().is_empty());
            }
            let function = functions[1];
            *activation.context.max_execution_duration = Duration::ZERO;
            *activation.context.actions_since_timeout_check = 9999;
            assert!(
                function
                    .call(&mut activation, object.into(), FunctionArgs::empty())
                    .is_err()
            );
            assert_eq!(*activation.context.actions_since_timeout_check, 0);
            assert!(activation.avm2().call_stack().borrow().is_empty());
            *activation.context.max_execution_duration = Duration::from_secs(15);
            // The next ordinary invocation must still see a valid, empty frame.
            activation.context.avm2.set_optimizer_enabled(false);
            assert_eq!(
                function
                    .call(&mut activation, object.into(), FunctionArgs::empty())
                    .unwrap(),
                Value::Bool(true)
            );
        });
}
