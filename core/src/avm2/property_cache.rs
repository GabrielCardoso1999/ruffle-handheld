//! Bounded trait resolution for static names with runtime receiver types.
//!
//! Cache binding descriptors, never property values or call results. Vtable
//! traits are immutable after construction. Dynamic/prototype lookup, XML,
//! Proxy, accessors and slot coercions still use the normal execution paths.
use super::Multiname;
use super::property::Property;
use super::vtable::{VTable, WeakVTable};
use gc_arena::{Collect, Gc, GcWeak};

const SETS: usize = 512;
const WAYS: usize = 2;

#[derive(Clone, Copy)]
pub(super) enum Access {
    Get = 0,
    Set = 1,
    Call = 2,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Outcome {
    Hit,
    Miss { evicted: bool },
    Disabled,
}

#[derive(Clone, Copy, Collect)]
#[collect(no_drop)]
struct Entry<'gc> {
    name: GcWeak<'gc, Multiname<'gc>>,
    vtable: WeakVTable<'gc>,
    binding: Option<Property>,
}

#[derive(Collect)]
#[collect(no_drop)]
pub(super) struct PropertyCache<'gc> {
    // Allocate once on first use, never as part of each Method/Op/object.
    sets: Box<[[Option<Entry<'gc>>; WAYS]]>,
    enabled: bool,
}

impl Default for PropertyCache<'_> {
    fn default() -> Self {
        Self {
            sets: Box::new([]),
            enabled: true,
        }
    }
}

impl<'gc> PropertyCache<'gc> {
    pub(super) fn from_env() -> Self {
        Self {
            enabled: std::env::var_os("TRIMUI_DISABLE_PROPERTY_CACHE").is_none(),
            ..Self::default()
        }
    }

    fn index(name: Gc<'gc, Multiname<'gc>>, vtable: VTable<'gc>) -> usize {
        // Mix allocation addresses, discarding their alignment. Exact weak
        // identities are checked after hashing; collisions only cause misses.
        let a = (Gc::as_ptr(name) as usize) >> 3;
        let b = vtable.cache_key() >> 3;
        let key = a.wrapping_mul(0x9e3779b1) ^ b.rotate_left(13);
        (key ^ (key >> 11)) & (SETS - 1)
    }

    pub(super) fn resolve(
        &mut self,
        name: Gc<'gc, Multiname<'gc>>,
        vtable: VTable<'gc>,
    ) -> (Option<Property>, Outcome) {
        assert!(
            !name.has_lazy_component(),
            "runtime names cannot share a static cache key"
        );
        if !self.enabled {
            return (vtable.get_trait(&name), Outcome::Disabled);
        }
        if self.sets.is_empty() {
            self.sets = vec![[None; WAYS]; SETS].into_boxed_slice();
        }
        let set = &mut self.sets[Self::index(name, vtable)];
        for way in 0..WAYS {
            if let Some(entry) = set[way] {
                // Weak control blocks prevent address reuse. We compare with
                // live caller keys and never dereference/upgrade cached keys.
                if entry.name.as_ptr() == Gc::as_ptr(name) && entry.vtable.matches(vtable) {
                    set.swap(0, way);
                    return (entry.binding, Outcome::Hit);
                }
            }
        }
        let binding = vtable.get_trait(&name);
        let evicted = set[WAYS - 1].is_some();
        set.rotate_right(1);
        set[0] = Some(Entry {
            name: Gc::downgrade(name),
            vtable: vtable.downgrade(),
            binding,
        });
        (binding, Outcome::Miss { evicted })
    }

    pub(super) fn allocated_bytes(&self) -> usize {
        self.sets.len() * std::mem::size_of::<[Option<Entry<'gc>>; WAYS]>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::avm2::api_version::ApiVersion;
    use crate::avm2::object::ScriptObject;
    use crate::avm2::traits::Trait;
    use crate::avm2::{Activation, Class, FunctionArgs, Namespace, QName, TObject, Value};
    use crate::player::PlayerBuilder;
    use crate::string::AvmString;
    use gc_arena::{Arena, Rootable};

    #[test]
    fn bytecode_preserves_runtime_names_call_receiver_and_void_stack_effect() {
        use crate::avm2::object::FunctionObject;
        use crate::avm2::scope::ScopeChain;
        use crate::avm2::script::TranslationUnit;
        use swf::avm2::types as abc;
        fn index<T>(value: u32) -> abc::Index<T> {
            abc::Index::new(value)
        }
        let static_name = index(1);
        let runtime_name = index(2);
        let get_receiver = abc::Op::GetLocal { index: 1 };
        let get_name = abc::Op::GetLocal { index: 2 };
        let get_arg = abc::Op::GetLocal { index: 3 };
        let programs = [
            vec![
                get_receiver.clone(),
                get_name.clone(),
                abc::Op::GetProperty {
                    index: runtime_name,
                },
                abc::Op::ReturnValue,
            ],
            vec![
                get_receiver.clone(),
                get_name.clone(),
                abc::Op::CallProperty {
                    index: static_name,
                    num_args: 1,
                },
                abc::Op::ReturnValue,
            ],
            vec![
                get_receiver.clone(),
                get_name.clone(),
                abc::Op::CallPropLex {
                    index: static_name,
                    num_args: 1,
                },
                abc::Op::ReturnValue,
            ],
            vec![
                get_receiver.clone(),
                get_name.clone(),
                abc::Op::CallPropVoid {
                    index: static_name,
                    num_args: 1,
                },
                abc::Op::PushTrue,
                abc::Op::ReturnValue,
            ],
            vec![
                get_receiver.clone(),
                get_name.clone(),
                get_arg.clone(),
                abc::Op::CallProperty {
                    index: runtime_name,
                    num_args: 1,
                },
                abc::Op::ReturnValue,
            ],
            vec![
                get_receiver.clone(),
                get_name.clone(),
                get_arg.clone(),
                abc::Op::SetProperty {
                    index: runtime_name,
                },
                get_receiver.clone(),
                get_name.clone(),
                abc::Op::GetProperty {
                    index: runtime_name,
                },
                abc::Op::ReturnValue,
            ],
        ];
        let mut file = abc::AbcFile {
            major_version: 46,
            minor_version: 16,
            constant_pool: abc::ConstantPool {
                ints: vec![],
                uints: vec![],
                doubles: vec![],
                strings: vec![b"hasOwnProperty".to_vec()],
                namespaces: vec![abc::Namespace::Package(index(0))],
                namespace_sets: vec![vec![index(1)]],
                multinames: vec![
                    abc::Multiname::QName {
                        namespace: index(1),
                        name: index(1),
                    },
                    abc::Multiname::MultinameL {
                        namespace_set: index(1),
                    },
                ],
            },
            methods: vec![],
            method_bodies: vec![],
            metadata: vec![],
            instances: vec![],
            classes: vec![],
            scripts: vec![],
        };
        for (i, ops) in programs.iter().enumerate() {
            let mut code = Vec::new();
            let mut writer = swf::avm2::write::Writer::new(&mut code);
            for op in ops {
                writer.write_op(op).unwrap();
            }
            file.methods.push(abc::Method {
                name: index(0),
                params: (0..3)
                    .map(|_| abc::MethodParam {
                        name: None,
                        kind: index(0),
                        default_value: None,
                    })
                    .collect(),
                return_type: index(0),
                flags: abc::MethodFlags::empty(),
                body: Some(index(i as u32)),
            });
            file.method_bodies.push(abc::MethodBody {
                method: index(i as u32),
                max_stack: 3,
                num_locals: 4,
                init_scope_depth: 0,
                max_scope_depth: 0,
                code,
                exceptions: vec![],
                traits: vec![],
            });
        }
        let player = PlayerBuilder::new().build();
        player
            .lock()
            .unwrap()
            .mutate_with_update_context(|context| {
                let receiver = Value::from(ScriptObject::new_object(context));
                let mut activation = Activation::from_nothing(context);
                let domain = activation.avm2().stage_domain();
                let unit = TranslationUnit::from_abc(
                    file,
                    domain,
                    None,
                    activation.caller_movie_or_root(),
                    activation.gc(),
                );
                let mut functions = Vec::new();
                for i in 0..programs.len() {
                    let method = unit
                        .load_method(index(i as u32), true, &mut activation)
                        .unwrap();
                    method
                        .associate(
                            &mut activation,
                            super::super::method::MethodAssociation::freestanding(),
                        )
                        .unwrap();
                    functions.push(FunctionObject::from_method(
                        activation.context,
                        method,
                        ScopeChain::new(domain),
                        None,
                        None,
                    ));
                }
                let a = AvmString::new_ascii_static(activation.gc(), b"a");
                let b = AvmString::new_ascii_static(activation.gc(), b"b");
                receiver
                    .set_public_property(a, Value::Integer(11), &mut activation)
                    .unwrap();
                receiver
                    .set_public_property(b, Value::Integer(22), &mut activation)
                    .unwrap();
                for (name, expected) in [(a, 11), (b, 22), (a, 11)] {
                    let args = [receiver, Value::from(name)];
                    let result = functions[0]
                        .call(&mut activation, receiver, FunctionArgs::from_slice(&args))
                        .unwrap();
                    assert_eq!(result.as_i32(), expected);
                }
                let method_name = AvmString::new_ascii_static(activation.gc(), b"hasOwnProperty");
                let prototype_function = receiver
                    .get_public_property(method_name, &mut activation)
                    .unwrap();
                let lex_expected = prototype_function
                    .call(
                        &mut activation,
                        Value::Null,
                        FunctionArgs::from_slice(&[a.into()]),
                    )
                    .unwrap();
                for _ in 0..2 {
                    let args = [receiver, Value::from(a)];
                    let result = functions[1]
                        .call(&mut activation, receiver, FunctionArgs::from_slice(&args))
                        .unwrap();
                    assert!(matches!(result, Value::Bool(true)));
                    let result = functions[2]
                        .call(&mut activation, receiver, FunctionArgs::from_slice(&args))
                        .unwrap();
                    assert_eq!(result, lex_expected);
                    let result = functions[3]
                        .call(&mut activation, receiver, FunctionArgs::from_slice(&args))
                        .unwrap();
                    assert!(matches!(result, Value::Bool(true)));
                    let result = functions[4]
                        .call(
                            &mut activation,
                            receiver,
                            FunctionArgs::from_slice(&[receiver, method_name.into(), a.into()]),
                        )
                        .unwrap();
                    assert!(matches!(result, Value::Bool(true)));
                }
                for (name, value) in [(a, 33), (b, 44), (a, 55)] {
                    let result = functions[5]
                        .call(
                            &mut activation,
                            receiver,
                            FunctionArgs::from_slice(&[
                                receiver,
                                name.into(),
                                Value::Integer(value),
                            ]),
                        )
                        .unwrap();
                    assert_eq!(result.as_i32(), value);
                }
            });
    }

    #[test]
    fn weak_keys_do_not_keep_names_or_vtables_alive_and_capacity_is_bounded() {
        let mut arena = Arena::<Rootable![PropertyCache<'_>]>::new(|_| PropertyCache::default());
        arena.mutate_root(|mc, cache| {
            let table = VTable::empty(mc);
            let name = Gc::new(
                mc,
                Multiname::new(
                    Namespace::any(),
                    AvmString::new_ascii_static(mc, b"missing"),
                ),
            );
            assert_eq!(
                cache.resolve(name, table),
                (None, Outcome::Miss { evicted: false })
            );
            assert_eq!(cache.resolve(name, table), (None, Outcome::Hit));
            let mut disabled = PropertyCache {
                enabled: false,
                ..PropertyCache::default()
            };
            assert_eq!(disabled.resolve(name, table), (None, Outcome::Disabled));
            assert_eq!(disabled.allocated_bytes(), 0);
        });
        arena.finish_cycle();
        arena.mutate(|_, cache| {
            let entry = cache.sets.iter().flatten().flatten().next().unwrap();
            assert!(entry.name.is_dropped());
            assert!(entry.vtable.is_dropped());
        });
        arena.mutate_root(|mc, cache| {
            for _ in 0..SETS * WAYS * 8 {
                let table = VTable::empty(mc);
                let name = Gc::new(
                    mc,
                    Multiname::new(
                        Namespace::any(),
                        AvmString::new_ascii_static(mc, b"missing"),
                    ),
                );
                assert!(matches!(cache.resolve(name, table).1, Outcome::Miss { .. }));
            }
            assert!(cache.allocated_bytes() <= 128 * 1024);
            assert_eq!(cache.sets.len(), SETS);
        });
        arena.finish_cycle();
        arena.mutate(|_, cache| {
            for entry in cache.sets.iter().flatten().flatten() {
                assert!(entry.name.is_dropped());
                assert!(entry.vtable.is_dropped());
            }
        });
    }

    #[test]
    fn receiver_types_and_namespaces_do_not_share_wrong_slot_bindings() {
        let player = PlayerBuilder::new().build();
        player
            .lock()
            .unwrap()
            .mutate_with_update_context(|context| {
                let public = context.avm2.namespaces.public_vm_internal();
                let package = AvmString::new_ascii_static(context.gc(), b"other");
                let other = Namespace::package(package, ApiVersion::SWF_16, &mut context.strings);
                let local = AvmString::new_ascii_static(context.gc(), b"token");
                let public_name = Gc::new(context.gc(), Multiname::new(public, local));
                let other_name = Gc::new(context.gc(), Multiname::new(other, local));
                let parent = context.avm2.class_defs().object;
                let domain = context.avm2.stage_domain();
                let mut receivers = Vec::new();
                for (i, reverse) in [false, true].into_iter().enumerate() {
                    let mut traits = vec![
                        Trait::from_const(
                            QName::new(public, local),
                            None,
                            Some(Value::Integer(10 + i as i32)),
                            domain,
                        ),
                        Trait::from_const(
                            QName::new(other, local),
                            None,
                            Some(Value::Integer(20 + i as i32)),
                            domain,
                        ),
                    ];
                    if reverse {
                        traits.reverse();
                    }
                    let class = Class::custom_new(
                        QName::new(
                            public,
                            AvmString::new_utf8(context.gc(), format!("CacheType{i}")),
                        ),
                        Some(parent),
                        None,
                        traits.into_boxed_slice(),
                        context.gc(),
                    );
                    class
                        .init_vtable_with_interfaces(context, Box::new([]))
                        .unwrap();
                    receivers.push(Value::from(ScriptObject::custom_object(
                        context.gc(),
                        class,
                        None,
                        class.vtable(),
                    )));
                }
                let mut activation = Activation::from_nothing(context);
                for _ in 0..3 {
                    for (i, receiver) in receivers.iter().enumerate() {
                        assert_eq!(
                            activation
                                .get_property_cached(*receiver, public_name)
                                .unwrap()
                                .as_i32(),
                            10 + i as i32
                        );
                        assert_eq!(
                            activation
                                .get_property_cached(*receiver, other_name)
                                .unwrap()
                                .as_i32(),
                            20 + i as i32
                        );
                        assert!(
                            activation
                                .set_property_cached(*receiver, public_name, Value::Integer(99))
                                .is_err()
                        );
                    }
                }
                assert!(
                    activation
                        .get_property_cached(Value::Null, public_name)
                        .is_err()
                );
                assert!(
                    activation
                        .set_property_cached(Value::Undefined, public_name, Value::Null)
                        .is_err()
                );
                assert!(
                    activation
                        .call_property_cached(Value::Null, public_name, FunctionArgs::empty())
                        .is_err()
                );
            });
    }

    #[test]
    fn cached_misses_still_observe_dynamic_values_functions_and_prototype_changes() {
        let player = PlayerBuilder::new().build();
        player
            .lock()
            .unwrap()
            .mutate_with_update_context(|context| {
                let public = context.avm2.namespaces.public_vm_internal();
                let local = AvmString::new_ascii_static(context.gc(), b"changing");
                let name = Gc::new(context.gc(), Multiname::new(public, local));
                let receiver = ScriptObject::new_object(context);
                let first = ScriptObject::new_object(context);
                let second = ScriptObject::new_object(context);
                let mut activation = Activation::from_nothing(context);
                assert!(matches!(
                    activation
                        .get_property_cached(receiver.into(), name)
                        .unwrap(),
                    Value::Undefined
                ));
                activation
                    .set_property_cached(receiver.into(), name, Value::Integer(7))
                    .unwrap();
                assert_eq!(
                    activation
                        .get_property_cached(receiver.into(), name)
                        .unwrap()
                        .as_i32(),
                    7
                );
                assert!(
                    Value::from(receiver)
                        .delete_property(&mut activation, &name)
                        .unwrap()
                );
                Value::from(first)
                    .set_property(&name, Value::Integer(8), &mut activation)
                    .unwrap();
                Value::from(second)
                    .set_property(&name, Value::Integer(9), &mut activation)
                    .unwrap();
                receiver.set_proto(activation.gc(), first);
                assert_eq!(
                    activation
                        .get_property_cached(receiver.into(), name)
                        .unwrap()
                        .as_i32(),
                    8
                );
                receiver.set_proto(activation.gc(), second);
                assert_eq!(
                    activation
                        .get_property_cached(receiver.into(), name)
                        .unwrap()
                        .as_i32(),
                    9
                );
                let dispatcher = activation.avm2().classes().eventdispatcher;
                let first_listener = dispatcher.construct(&mut activation, &[]).unwrap();
                let second_listener = dispatcher.construct(&mut activation, &[]).unwrap();
                let method_name = AvmString::new_ascii_static(activation.gc(), b"hasEventListener");
                let first_fn = first_listener
                    .get_public_property(method_name, &mut activation)
                    .unwrap();
                let second_fn = second_listener
                    .get_public_property(method_name, &mut activation)
                    .unwrap();
                let event = Value::from(local);
                let add = AvmString::new_ascii_static(activation.gc(), b"addEventListener");
                first_listener
                    .call_public_property(
                        add,
                        FunctionArgs::from_slice(&[event, first_fn]),
                        &mut activation,
                    )
                    .unwrap();
                for (function, expected) in [(first_fn, true), (second_fn, false), (first_fn, true)]
                {
                    activation
                        .set_property_cached(receiver.into(), name, function)
                        .unwrap();
                    let result = activation
                        .call_property_cached(
                            receiver.into(),
                            name,
                            FunctionArgs::from_slice(&[event]),
                        )
                        .unwrap();
                    assert!(matches!(result, Value::Bool(v) if v == expected));
                }
            });
    }

    #[test]
    fn slots_accessors_methods_and_xml_keep_normal_execution_semantics() {
        let player = PlayerBuilder::new().build();
        player
            .lock()
            .unwrap()
            .mutate_with_update_context(|context| {
                let public = context.avm2.namespaces.public_vm_internal();
                let x = Gc::new(
                    context.gc(),
                    Multiname::new(public, AvmString::new_ascii_static(context.gc(), b"x")),
                );
                let method = Gc::new(
                    context.gc(),
                    Multiname::new(
                        public,
                        AvmString::new_ascii_static(context.gc(), b"hasEventListener"),
                    ),
                );
                let point_class = context.avm2.classes().point;
                let sprite_class = context.avm2.classes().sprite;
                let xml_class = context.avm2.classes().xml;
                let mut activation = Activation::from_nothing(context);
                let point = point_class.construct(&mut activation, &[]).unwrap();
                let sprite = sprite_class.construct(&mut activation, &[]).unwrap();
                // Slot coercion and getter/setter execution must happen on every hit.
                for value in [3.5, 7.25] {
                    let input =
                        Value::from(AvmString::new_utf8(activation.gc(), value.to_string()));
                    activation.set_property_cached(point, x, input).unwrap();
                    assert_eq!(
                        activation.get_property_cached(point, x).unwrap().as_f64(),
                        value
                    );
                    activation
                        .set_property_cached(sprite, x, Value::Number(value))
                        .unwrap();
                    assert_eq!(
                        activation.get_property_cached(sprite, x).unwrap().as_f64(),
                        value
                    );
                }
                let first = activation.get_property_cached(sprite, method).unwrap();
                let repeated = activation.get_property_cached(sprite, method).unwrap();
                assert_eq!(first.as_object(), repeated.as_object());
                let event = Value::from(AvmString::new_ascii_static(activation.gc(), b"cacheTest"));
                for _ in 0..2 {
                    assert!(matches!(
                        activation
                            .call_property_cached(
                                sprite,
                                method,
                                FunctionArgs::from_slice(&[event])
                            )
                            .unwrap(),
                        Value::Bool(false)
                    ));
                }
                let text = Value::from(AvmString::new_ascii_static(
                    activation.gc(),
                    b"<root><toString>child</toString></root>",
                ));
                let xml = xml_class.construct(&mut activation, &[text]).unwrap();
                let to_string = Gc::new(
                    activation.gc(),
                    Multiname::new(
                        public,
                        AvmString::new_ascii_static(activation.gc(), b"toString"),
                    ),
                );
                let expected = xml
                    .get_property(&to_string, &mut activation)
                    .unwrap()
                    .coerce_to_string(&mut activation)
                    .unwrap();
                for _ in 0..2 {
                    let actual = activation
                        .get_property_cached(xml, to_string)
                        .unwrap()
                        .coerce_to_string(&mut activation)
                        .unwrap();
                    assert_eq!(actual, expected);
                }
                // The same name across different receiver/primitive vtables
                // must dispatch the current method and read current state.
                for receiver in [point, sprite, Value::Bool(true), Value::Integer(42)] {
                    let expected = receiver
                        .call_property(&to_string, FunctionArgs::empty(), &mut activation)
                        .unwrap();
                    for _ in 0..2 {
                        let actual = activation
                            .call_property_cached(receiver, to_string, FunctionArgs::empty())
                            .unwrap();
                        assert_eq!(
                            actual.coerce_to_string(&mut activation).unwrap(),
                            expected.coerce_to_string(&mut activation).unwrap()
                        );
                    }
                }
            });
    }
}
