use crate::avm2::object::{FunctionObject, ScriptObject};
use crate::avm2::op::Op;
use crate::avm2::scope::ScopeChain;
use crate::avm2::script::TranslationUnit;
use crate::avm2::{Activation, FunctionArgs, Value};
use crate::player::PlayerBuilder;
use crate::string::AvmString;
use swf::avm2::types as abc;

#[test]
fn numeric_branch_fusion_preserves_entry_points_and_remaps_both_directions() {
    use super::{nop_remover, peephole};
    use std::cell::Cell;
    use std::collections::HashSet;
    for (target, guarded, expected_target) in [(0, None, 0), (7, None, 5), (7, Some(3), 6)] {
        let ops = [
            Op::GetLocal { index: 1 },
            Op::GetLocal { index: 2 },
            Op::LessThanNumeric,
            Op::IfFalse { offset: target },
            Op::PushInt { value: 1 },
            Op::ReturnValue { return_type: None },
            Op::Nop,
            Op::PushInt { value: 2 },
            Op::ReturnValue { return_type: None },
        ]
        .map(Cell::new);
        let mut targets = HashSet::from([target]);
        targets.extend(guarded);
        peephole::postprocess_peephole(&ops, &targets, true);
        let mut code: Vec<_> = ops.iter().map(Cell::get).collect();
        nop_remover::remove_nops(&mut code, &mut []);
        if guarded.is_some() {
            assert!(matches!(code[2], Op::LessThanNumeric));
            assert!(matches!(code[3], Op::IfFalse { offset } if offset == expected_target));
        } else {
            assert!(
                matches!(code[2], Op::IfLessThanNumeric { offset, jump_if_true: false } if offset == expected_target)
            );
        }
    }
}

fn index<T>(value: u32) -> abc::Index<T> {
    abc::Index::new(value)
}

fn numeric_op(op: &Op<'_>) -> bool {
    matches!(
        op,
        Op::AddNumeric
            | Op::SubtractNumeric
            | Op::MultiplyNumeric
            | Op::DivideNumeric
            | Op::ModuloNumeric
            | Op::EqualsNumeric
            | Op::LessThanNumeric
            | Op::LessEqualsNumeric
            | Op::GreaterThanNumeric
            | Op::GreaterEqualsNumeric
            | Op::IfEqualsNumeric { .. }
            | Op::IfLessThanNumeric { .. }
            | Op::IfLessEqualsNumeric { .. }
            | Op::IfGreaterThanNumeric { .. }
            | Op::IfGreaterEqualsNumeric { .. }
    )
}

#[test]
fn numeric_specialization_matches_generic_execution_and_requires_both_types() {
    let arithmetic = [
        abc::Op::Add,
        abc::Op::Subtract,
        abc::Op::Multiply,
        abc::Op::Divide,
        abc::Op::Modulo,
        abc::Op::Equals,
        abc::Op::StrictEquals,
        abc::Op::LessThan,
        abc::Op::LessEquals,
        abc::Op::GreaterThan,
        abc::Op::GreaterEquals,
    ];
    let mut programs: Vec<_> = arithmetic
        .into_iter()
        .map(|op| vec![op, abc::Op::ReturnValue])
        .collect();
    for branch in [
        abc::Op::IfEq { offset: 3 },
        abc::Op::IfNe { offset: 3 },
        abc::Op::IfStrictEq { offset: 3 },
        abc::Op::IfStrictNe { offset: 3 },
        abc::Op::IfLt { offset: 3 },
        abc::Op::IfNlt { offset: 3 },
        abc::Op::IfLe { offset: 3 },
        abc::Op::IfNle { offset: 3 },
        abc::Op::IfGt { offset: 3 },
        abc::Op::IfNgt { offset: 3 },
        abc::Op::IfGe { offset: 3 },
        abc::Op::IfNge { offset: 3 },
    ] {
        programs.push(vec![
            branch,
            abc::Op::PushByte { value: 1 },
            abc::Op::ReturnValue,
            abc::Op::PushByte { value: 2 },
            abc::Op::ReturnValue,
        ]);
    }
    let mut file = abc::AbcFile {
        major_version: 46,
        minor_version: 16,
        constant_pool: abc::ConstantPool {
            ints: vec![],
            uints: vec![],
            doubles: vec![],
            strings: vec![b"Number".to_vec(), b"int".to_vec(), b"uint".to_vec()],
            namespaces: vec![abc::Namespace::Package(index(0))],
            namespace_sets: vec![],
            multinames: (1..=3)
                .map(|i| abc::Multiname::QName {
                    namespace: index(1),
                    name: index(i),
                })
                .collect(),
        },
        methods: vec![],
        method_bodies: vec![],
        metadata: vec![],
        instances: vec![],
        classes: vec![],
        scripts: vec![],
    };
    let mut specialized = Vec::new();
    for left in 0..=3 {
        for right in 0..=3 {
            for program in &programs {
                let mut code = Vec::new();
                let mut writer = swf::avm2::write::Writer::new(&mut code);
                for op in [
                    abc::Op::GetLocal { index: 1 },
                    abc::Op::GetLocal { index: 2 },
                ]
                .iter()
                .chain(program)
                {
                    writer.write_op(&op).unwrap();
                }
                let id = file.methods.len() as u32;
                file.methods.push(abc::Method {
                    name: index(0),
                    return_type: index(0),
                    params: [left, right]
                        .map(|kind| abc::MethodParam {
                            name: None,
                            kind: index(kind),
                            default_value: None,
                        })
                        .to_vec(),
                    flags: abc::MethodFlags::empty(),
                    body: Some(index(id)),
                });
                file.method_bodies.push(abc::MethodBody {
                    method: index(id),
                    max_stack: 2,
                    num_locals: 3,
                    init_scope_depth: 0,
                    max_scope_depth: 0,
                    code,
                    exceptions: vec![],
                    traits: vec![],
                });
                specialized.push(left != 0 && right != 0);
            }
        }
    }
    let mut runs = Vec::new();
    for enabled in [false, true] {
        let player = PlayerBuilder::new()
            .with_avm2_optimizer_enabled(enabled)
            .build();
        let results = player
            .lock()
            .unwrap()
            .mutate_with_update_context(|context| {
                let receiver = Value::from(ScriptObject::new_object(context));
                let mut activation = Activation::from_nothing(context);
                let domain = activation.avm2().stage_domain();
                let unit = TranslationUnit::from_abc(
                    file.clone(),
                    domain,
                    None,
                    activation.caller_movie_or_root(),
                    activation.gc(),
                );
                let numbers = [
                    0.0,
                    -0.0,
                    f64::NAN,
                    f64::from_bits(0x7ff8_0000_0000_1234),
                    f64::from_bits(0xfff8_0000_0000_5678),
                    f64::INFINITY,
                    f64::NEG_INFINITY,
                    1.0,
                    -1.0,
                    1.5,
                    -3.25,
                    32768.0,
                    65536.0,
                    i32::MAX as f64,
                    i32::MIN as f64,
                    u32::MAX as f64,
                    4294967296.0,
                ];
                let mut inputs: Vec<_> = numbers.into_iter().map(Value::Number).collect();
                inputs.extend([
                    Value::Integer(0),
                    Value::Integer(7),
                    Value::Integer(-11),
                    Value::Null,
                    Value::Undefined,
                    Value::Bool(true),
                    Value::from(AvmString::new_utf8(activation.gc(), "3")),
                    receiver,
                ]);
                let mut results = Vec::new();
                for (id, expected) in specialized.iter().enumerate() {
                    let method = unit
                        .load_method(index(id as u32), true, &mut activation)
                        .unwrap();
                    method
                        .associate(
                            &mut activation,
                            crate::avm2::method::MethodAssociation::freestanding(),
                        )
                        .unwrap();
                    let function = FunctionObject::from_method(
                        activation.context,
                        method,
                        ScopeChain::new(domain),
                        None,
                        None,
                    );
                    for (i, &left) in inputs.iter().enumerate() {
                        for (j, &right) in inputs.iter().enumerate() {
                            let checks_before = *activation.context.actions_since_timeout_check;
                            let value = function
                                .call(
                                    &mut activation,
                                    receiver,
                                    FunctionArgs::from_slice(&[left, right]),
                                )
                                .unwrap();
                            if i == 0 && j == 1 {
                                // The preceding call has initialized this method
                                // and its parameter classes. Count only this call.
                                let checks = (*activation.context.actions_since_timeout_check
                                    + 10000
                                    - checks_before)
                                    % 10000;
                                assert_eq!(checks, if id % programs.len() >= 11 { 2 } else { 1 });
                            }
                            let fingerprint = match value {
                                Value::Integer(i) => format!("int:{i}"),
                                Value::Number(n) => format!("number:{:016x}", n.to_bits()),
                                Value::Bool(b) => format!("bool:{b}"),
                                Value::String(s) => format!("string:{}", s.to_utf8_lossy()),
                                other => panic!("unexpected arithmetic result {other:?}"),
                            };
                            results.push(fingerprint);
                        }
                        if i == 0 {
                            assert_eq!(
                                method
                                    .get_verified_info()
                                    .parsed_code
                                    .iter()
                                    .any(numeric_op),
                                enabled && *expected,
                                "method {id}"
                            );
                        }
                    }
                }
                results
            });
        runs.push(results);
    }
    assert_eq!(runs[0].len(), runs[1].len());
    for (i, (generic, specialized)) in runs[0].iter().zip(&runs[1]).enumerate() {
        assert_eq!(generic, specialized, "execution case {i}");
    }
}
