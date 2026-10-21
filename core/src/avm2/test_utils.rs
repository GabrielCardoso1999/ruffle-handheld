//! Bytecode fixtures for interpreter/lifecycle regression tests.
use super::method::MethodAssociation;
use super::object::FunctionObject;
use super::scope::ScopeChain;
use super::script::TranslationUnit;
use super::{Activation, Object};
use crate::context::UpdateContext;
use swf::avm2::types as abc;

fn index<T>(n: u32) -> abc::Index<T> {
    abc::Index::new(n)
}

// Real bytecode writes a dynamic marker and optionally replaces its own script
// through MovieClip.addFrameScript while the frame-script phase is active.
pub(crate) fn frame_marker_script<'gc>(
    context: &mut UpdateContext<'gc>,
    marker: u8,
    replace: bool,
) -> Object<'gc> {
    let mut ops = vec![
        abc::Op::GetLocal { index: 0 },
        abc::Op::PushByte { value: marker },
        abc::Op::SetProperty { index: index(1) },
    ];
    if replace {
        ops.extend([
            abc::Op::GetLocal { index: 0 },
            abc::Op::PushByte { value: 0 },
            abc::Op::GetLocal { index: 0 },
            abc::Op::GetProperty { index: index(2) },
            abc::Op::CallPropVoid {
                index: index(3),
                num_args: 2,
            },
        ]);
    }
    ops.push(abc::Op::ReturnVoid);
    let mut code = Vec::new();
    let mut writer = swf::avm2::write::Writer::new(&mut code);
    for op in &ops {
        writer.write_op(op).unwrap();
    }
    let file = abc::AbcFile {
        major_version: 46,
        minor_version: 16,
        constant_pool: abc::ConstantPool {
            ints: vec![],
            uints: vec![],
            doubles: vec![],
            strings: vec![
                b"marker".to_vec(),
                b"replacement".to_vec(),
                b"addFrameScript".to_vec(),
            ],
            namespaces: vec![abc::Namespace::Package(index(0))],
            namespace_sets: vec![],
            multinames: (1..=3)
                .map(|n| abc::Multiname::QName {
                    namespace: index(1),
                    name: index(n),
                })
                .collect(),
        },
        methods: vec![abc::Method {
            name: index(0),
            params: vec![],
            return_type: index(0),
            flags: abc::MethodFlags::empty(),
            body: Some(index(0)),
        }],
        method_bodies: vec![abc::MethodBody {
            method: index(0),
            max_stack: 3,
            num_locals: 1,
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
    let mut activation = Activation::from_nothing(context);
    let domain = activation.avm2().stage_domain();
    let unit = TranslationUnit::from_abc(
        file,
        domain,
        None,
        activation.caller_movie_or_root(),
        activation.gc(),
    );
    let method = unit.load_method(index(0), true, &mut activation).unwrap();
    method
        .associate(&mut activation, MethodAssociation::freestanding())
        .unwrap();
    FunctionObject::from_method(
        activation.context,
        method,
        ScopeChain::new(domain),
        None,
        None,
    )
    .into()
}

/// Event listeners invoke unbound functions with the global as `this`.
pub(crate) fn bound_marker_handler<'gc>(
    context: &mut UpdateContext<'gc>,
    marker: u8,
    receiver: Object<'gc>,
) -> Object<'gc> {
    let callable = frame_marker_script(context, marker, false);
    let method = callable
        .as_function_object()
        .unwrap()
        .executable()
        .as_method();
    let scope = ScopeChain::new(context.avm2.stage_domain());
    FunctionObject::from_method(context, method, scope, Some(receiver.into()), None).into()
}

/// A class whose inherited/own slots use the same lazy type metadata as ABC
/// traits. It deliberately leaves PropertyClass resolution to the runtime.
pub(crate) fn slot_class_fixture<'gc>(
    context: &mut UpdateContext<'gc>,
    parent: Option<super::Class<'gc>>,
    name: &'static str,
    types: &[Option<&'static str>],
) -> super::Class<'gc> {
    use super::traits::Trait;
    use super::{Class, Multiname, QName};
    use crate::string::AvmString;
    use gc_arena::Gc;
    let public = context.avm2.namespaces.public_vm_internal();
    let domain = context.avm2.stage_domain();
    let traits = types
        .iter()
        .enumerate()
        .map(|(i, kind)| {
            let name = QName::new(
                public,
                AvmString::new_utf8(context.gc(), format!("{name}_{i}")),
            );
            let kind = kind.map(|name| {
                Gc::new(
                    context.gc(),
                    Multiname::new(public, AvmString::new_utf8(context.gc(), name)),
                )
            });
            Trait::from_const(name, kind, None, domain)
        })
        .collect();
    let class = Class::custom_new(
        QName::new(public, AvmString::new_utf8(context.gc(), name)),
        parent,
        None,
        traits,
        context.gc(),
    );
    class
        .init_vtable_with_interfaces(context, Box::new([]))
        .unwrap();
    class
}
