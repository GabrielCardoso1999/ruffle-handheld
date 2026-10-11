//! Default AVM2 object impl

use crate::avm2::slot_storage::SlotStorage;

use crate::avm2::activation::Activation;
use crate::avm2::class::Class;
use crate::avm2::dynamic_map::{DynamicKey, DynamicMap};
use crate::avm2::error;
use crate::avm2::object::{ArrayObject, ClassObject, FunctionObject, Object, TObject};
use crate::avm2::value::Value;
use crate::avm2::vtable::VTable;
use crate::avm2::{Error, Multiname, QName};
use crate::context::UpdateContext;
use crate::string::AvmString;
use gc_arena::barrier::{field, unlock};
use gc_arena::{
    Collect, DynamicRoot, Gc, GcWeak, Mutation, Rootable,
    lock::{Lock, RefLock},
};
use std::cell::{Ref, RefMut};
use std::fmt::Debug;

/// A class instance allocator that allocates `ScriptObject`s.
pub fn scriptobject_allocator<'gc>(
    class: ClassObject<'gc>,
    activation: &mut Activation<'_, 'gc>,
) -> Result<Object<'gc>, Error<'gc>> {
    let base = ScriptObjectData::new(class);

    Ok(ScriptObject(Gc::new(activation.gc(), base)).into())
}

/// Default implementation of `avm2::Object`.
#[derive(Clone, Collect, Copy)]
#[collect(no_drop)]
pub struct ScriptObject<'gc>(pub Gc<'gc, ScriptObjectData<'gc>>);

#[derive(Clone, Collect, Copy, Debug)]
#[collect(no_drop)]
pub struct ScriptObjectWeak<'gc>(pub GcWeak<'gc, ScriptObjectData<'gc>>);

#[derive(Clone)]
pub struct ScriptObjectHandle(DynamicRoot<Rootable![ScriptObjectData<'_>]>);

impl ScriptObjectHandle {
    pub fn stash<'gc>(context: &UpdateContext<'gc>, this: ScriptObject<'gc>) -> Self {
        Self(context.dynamic_root.stash(context.gc(), this.0))
    }

    pub fn fetch<'gc>(&self, context: &UpdateContext<'gc>) -> ScriptObject<'gc> {
        ScriptObject(context.dynamic_root.fetch(&self.0))
    }
}

/// Cache only closures that have actually been requested. Sparse receivers use
/// sorted IDs, while densely populated caches retain direct indexed lookup.
#[derive(Clone, Collect)]
#[collect(no_drop)]
enum BoundMethodCache<'gc> {
    Sparse(Vec<(usize, FunctionObject<'gc>)>),
    Dense {
        methods: Vec<Option<FunctionObject<'gc>>>,
        occupied: usize,
    },
}

impl Default for BoundMethodCache<'_> {
    fn default() -> Self {
        Self::Sparse(Vec::new())
    }
}

impl<'gc> BoundMethodCache<'gc> {
    fn get(&self, id: usize) -> Option<FunctionObject<'gc>> {
        match self {
            Self::Dense { methods, .. } => methods.get(id).copied().flatten(),
            Self::Sparse(entries) if entries.len() <= 4 => {
                entries.iter().find(|(key, _)| *key == id).map(|(_, f)| *f)
            }
            Self::Sparse(entries) => entries
                .binary_search_by_key(&id, |(key, _)| *key)
                .ok()
                .map(|i| entries[i].1),
        }
    }

    fn insert(&mut self, id: usize, function: FunctionObject<'gc>) {
        // Avoid expanding a previously dense table when one high dispatch ID is
        // requested. Hysteresis limits conversions near the density boundary.
        if let Self::Dense { methods, occupied } = self {
            if id >= methods.len()
                && id
                    .checked_add(1)
                    .is_none_or(|length| length > occupied.saturating_add(1).saturating_mul(4))
            {
                let Self::Dense { methods, occupied } = std::mem::take(self) else {
                    unreachable!()
                };
                let mut entries = Vec::with_capacity(occupied + 1);
                entries.extend(
                    methods
                        .into_iter()
                        .enumerate()
                        .filter_map(|(id, f)| f.map(|f| (id, f))),
                );
                *self = Self::Sparse(entries);
            }
        }
        match self {
            Self::Dense { methods, occupied } => {
                if id >= methods.len() {
                    methods.resize(id + 1, None);
                }
                if methods[id].is_none() {
                    *occupied += 1;
                }
                methods[id] = Some(function);
            }
            Self::Sparse(entries) => {
                match entries.binary_search_by_key(&id, |(key, _)| *key) {
                    Ok(i) => entries[i].1 = function,
                    Err(i) => {
                        if entries.capacity() == 0 {
                            entries.reserve_exact(1);
                        }
                        entries.insert(i, (id, function));
                    }
                }
                if let Some(length) = entries.last().and_then(|(id, _)| id.checked_add(1)) {
                    if length <= entries.len().saturating_mul(2) {
                        let occupied = entries.len();
                        let mut methods = vec![None; length];
                        for (id, function) in entries.drain(..) {
                            methods[id] = Some(function);
                        }
                        *self = Self::Dense { methods, occupied };
                    }
                }
            }
        }
    }

    fn stats(&self) -> (usize, usize, usize) {
        let (slots, occupied, heap) = match self {
            Self::Sparse(entries) => (
                entries.last().map_or(0, |(id, _)| id.saturating_add(1)),
                entries.len(),
                entries.capacity() * std::mem::size_of::<(usize, FunctionObject<'gc>)>(),
            ),
            Self::Dense { methods, occupied } => (
                methods.len(),
                *occupied,
                methods.capacity() * std::mem::size_of::<Option<FunctionObject<'gc>>>(),
            ),
        };
        (slots, occupied, heap + std::mem::size_of::<Self>())
    }
}

// A receiver without cached closures holds only a nullable pointer, instead of
// a full Vec header. Cache contents remain strong, GC-traced references.
const _: () = assert!(
    std::mem::size_of::<Option<Box<BoundMethodCache<'_>>>>()
        < std::mem::size_of::<Vec<Option<FunctionObject<'_>>>>()
);

/// Base data common to all `TObject` implementations.
///
/// Host implementations of `TObject` should embed `ScriptObjectData` and
/// forward any trait method implementations it does not overwrite to this
/// struct.
#[derive(Clone)]
#[repr(align(8))]
pub struct ScriptObjectData<'gc> {
    /// Values stored on this object.
    values: RefLock<DynamicMap<DynamicKey<'gc>, Value<'gc>>>,

    /// Slots stored on this object.
    slots: SlotStorage<'gc>,

    /// Methods stored on this object.
    bound_methods: RefLock<Option<Box<BoundMethodCache<'gc>>>>,

    /// Implicit prototype of this script object.
    proto: Lock<Option<Object<'gc>>>,

    /// The `Class` that this is an instance of.
    instance_class: Class<'gc>,

    /// The table used for non-dynamic property lookups.
    vtable: Lock<VTable<'gc>>,
}

// SAFETY: all six fields are traced; the opaque slot buffer is scanned using
// its immutable vtable layout, skipping only non-reference primitive cells.
// Slot writes/remapping always go through Gc::write on this receiver, and no
// Drop implementation reads GC pointers. Future GC fields must be traced here.
unsafe impl<'gc> Collect<'gc> for ScriptObjectData<'gc> {
    fn trace<C: gc_arena::collect::Trace<'gc>>(&self, cc: &mut C) {
        cc.trace(&self.values);
        unsafe {
            self.slots.trace(self.vtable.get(), cc);
        }
        cc.trace(&self.bound_methods);
        cc.trace(&self.proto);
        cc.trace(&self.instance_class);
        cc.trace(&self.vtable);
    }
}

impl<'gc> TObject<'gc> for ScriptObject<'gc> {
    fn gc_base(&self) -> Gc<'gc, ScriptObjectData<'gc>> {
        self.0
    }
}

pub fn maybe_int_property(name: AvmString<'_>) -> DynamicKey<'_> {
    // TODO: this should use a custom implementation, not parse()
    // FP is much stricter here, only allowing pure natural numbers without sign or leading zeros
    if let Ok(val) = name.parse::<u32>() {
        DynamicKey::Uint(val)
    } else {
        DynamicKey::String(name)
    }
}

impl<'gc> ScriptObject<'gc> {
    /// Creates an instance of the Object class, exactly as if `new Object()`
    /// were called, but without going through any construction or call
    /// machinery (since it's unnecessary for the Object class).
    pub fn new_object(context: &mut UpdateContext<'gc>) -> Object<'gc> {
        let object_class = context.avm2.classes().object;

        ScriptObject(Gc::new(context.gc(), ScriptObjectData::new(object_class))).into()
    }

    /// Construct an instance with a possibly-none class and proto chain.
    /// NOTE: this is a low-level function.
    /// This should *not* be used unless you really need
    /// to do something low-level, weird or lazily initialize the object.
    /// You shouldn't let scripts observe this weirdness.
    ///
    /// The proper way to create a normal empty ScriptObject (AS "Object") is to call
    /// `ScriptObject::new_object(activation.context)`.
    ///
    /// Calling `custom_object(mc, object_class, object_class.prototype()` is
    /// technically also equivalent, but not recommended outside VM initialization code
    pub fn custom_object(
        mc: &Mutation<'gc>,
        class: Class<'gc>,
        proto: Option<Object<'gc>>,
        vtable: VTable<'gc>,
    ) -> Object<'gc> {
        ScriptObject(Gc::new(
            mc,
            ScriptObjectData::custom_new(class, proto, vtable),
        ))
        .into()
    }
}

impl<'gc> ScriptObjectData<'gc> {
    pub(crate) fn storage_stats(&self) -> crate::avm2::object_census::StorageStats {
        use crate::avm2::property::PropertyClass;
        let values = self.values.borrow();
        let mut stats = crate::avm2::object_census::StorageStats {
            objects: 1,
            base_bytes: std::mem::size_of::<Self>(),
            slots: self.vtable.get().slot_count(),
            slot_bytes: self.slots.bytes(),
            slot_baseline_bytes: self.vtable.get().slot_count() * std::mem::size_of::<Value<'gc>>(),
            slot_gc_scan_entries: self.slots.trace_entries(self.vtable.get()),
            packed_slot_objects: usize::from(!self.slots.boxed(self.vtable.get())),
            dynamic_entries: values.len(),
            empty_dynamic_objects: usize::from(values.is_empty()),
            dynamic_header_bytes: std::mem::size_of_val(&self.values),
            ..Default::default()
        };
        let vtable = self.vtable.get();
        for id in 0..vtable.slot_count() {
            let index = match vtable.slot_class(id) {
                Some(PropertyClass::Class(class))
                    if class.is_builtin_int()
                        || class.is_builtin_uint()
                        || class.is_builtin_boolean() =>
                {
                    0
                }
                Some(PropertyClass::Class(class)) if class.is_builtin_number() => 1,
                Some(PropertyClass::Class(_)) => 2,
                Some(PropertyClass::Any) => 3,
                _ => 4,
            };
            stats.slot_types[index] += 1;
        }
        stats
    }

    #[cfg(test)]
    pub(crate) fn custom_new_boxed(
        instance_class: Class<'gc>,
        proto: Option<Object<'gc>>,
        vtable: VTable<'gc>,
    ) -> Self {
        let mut data = Self::custom_new(instance_class, proto, vtable);
        data.slots = SlotStorage::new_boxed(vtable);
        data
    }

    /// Create new object data of a given class.
    /// This is a low-level function used to implement things like object allocators.
    pub fn new(instance_of: ClassObject<'gc>) -> Self {
        Self::custom_new(
            instance_of.inner_class_definition(),
            Some(instance_of.prototype()),
            instance_of.instance_vtable(),
        )
    }

    /// Create new custom object data of a given possibly-none class and prototype.
    /// This is a low-level function used to implement things like object allocators.
    /// This should *not* be used, unless you really need
    /// to do something weird or lazily initialize the object.
    /// You shouldn't let scripts observe this weirdness.
    pub fn custom_new(
        instance_class: Class<'gc>,
        proto: Option<Object<'gc>>,
        vtable: VTable<'gc>,
    ) -> Self {
        let slots = SlotStorage::new(vtable);

        ScriptObjectData {
            values: RefLock::new(Default::default()),
            slots,
            bound_methods: RefLock::new(None),
            proto: Lock::new(proto),
            instance_class,
            vtable: Lock::new(vtable),
        }
    }
}

#[derive(Clone, Copy)]
pub struct ScriptObjectWrapper<'gc>(pub Gc<'gc, ScriptObjectData<'gc>>);

impl<'gc> ScriptObjectWrapper<'gc> {
    /// Retrieve the values stored directly on this ScriptObjectData.
    pub fn values(&self) -> Ref<'_, DynamicMap<DynamicKey<'gc>, Value<'gc>>> {
        self.0.values.borrow()
    }

    pub fn values_mut(
        &self,
        mc: &Mutation<'gc>,
    ) -> RefMut<'_, DynamicMap<DynamicKey<'gc>, Value<'gc>>> {
        unlock!(Gc::write(mc, self.0), ScriptObjectData, values).borrow_mut()
    }

    fn bound_methods(&self) -> Ref<'_, Option<Box<BoundMethodCache<'gc>>>> {
        self.0.bound_methods.borrow()
    }

    fn bound_methods_mut(
        &self,
        mc: &Mutation<'gc>,
    ) -> RefMut<'_, Option<Box<BoundMethodCache<'gc>>>> {
        unlock!(Gc::write(mc, self.0), ScriptObjectData, bound_methods).borrow_mut()
    }

    pub fn get_property_local(
        self,
        multiname: &Multiname<'gc>,
        activation: &mut Activation<'_, 'gc>,
    ) -> Result<Value<'gc>, Error<'gc>> {
        let dynamic_lookup = get_dynamic_property(
            activation,
            multiname,
            Some(&*self.values()),
            self.proto(),
            self.instance_class(),
        )?;

        if let Some(value) = dynamic_lookup {
            Ok(value)
        } else {
            // Special case: Unresolvable properties on dynamic classes are treated
            // as dynamic properties that have not yet been set, and yield
            // `undefined`
            if self.is_sealed() {
                Err(error::make_reference_error(
                    activation,
                    error::ReferenceErrorCode::InvalidRead,
                    multiname,
                    self.instance_class(),
                ))
            } else {
                Ok(Value::Undefined)
            }
        }
    }

    pub fn set_property_local(
        self,
        multiname: &Multiname<'gc>,
        value: Value<'gc>,
        activation: &mut Activation<'_, 'gc>,
    ) -> Result<(), Error<'gc>> {
        if self.is_sealed() || !multiname.valid_dynamic_name() {
            return Err(error::make_reference_error(
                activation,
                error::ReferenceErrorCode::InvalidWrite,
                multiname,
                self.instance_class(),
            ));
        }

        let Some(local_name) = multiname.local_name() else {
            return Err(error::make_reference_error(
                activation,
                error::ReferenceErrorCode::InvalidWrite,
                multiname,
                self.instance_class(),
            ));
        };

        // Unbelievably cursed special case in avmplus:
        // https://github.com/adobe/avmplus/blob/858d034a3bd3a54d9b70909386435cf4aec81d21/core/ScriptObject.cpp#L311-L315
        let key = maybe_int_property(local_name);

        self.values_mut(activation.gc()).insert(key, value);
        Ok(())
    }

    pub fn delete_property_local(self, mc: &Mutation<'gc>, multiname: &Multiname<'gc>) -> bool {
        // TODO: FP behaves differently here in interpreter mode vs JIT mode
        if !multiname.valid_dynamic_name() {
            return false;
        }

        if let Some(name) = multiname.local_name() {
            let key = maybe_int_property(name);
            self.values_mut(mc).remove(&key);
            true
        } else {
            false
        }
    }

    #[inline(always)]
    pub fn get_slot(self, id: usize) -> Value<'gc> {
        // SAFETY: only set_vtable can change the layout, and it remaps first.
        unsafe { self.0.slots.get(self.vtable(), id) }
    }

    /// Set a slot by its index.
    pub fn set_slot(self, id: usize, value: Value<'gc>, mc: &Mutation<'gc>) {
        SlotStorage::set(
            field!(Gc::write(mc, self.0), ScriptObjectData, slots),
            self.vtable(),
            id,
            value,
        );
    }

    /// Allocation/occupancy snapshot used only by the optional AVM2 profiler.
    pub(crate) fn bound_method_cache_stats(self) -> (usize, usize, usize) {
        self.bound_methods()
            .as_ref()
            .map_or((0, 0, 0), |cache| cache.stats())
    }

    /// Retrieve a bound method from the method table.
    pub fn get_bound_method(self, id: usize) -> Option<FunctionObject<'gc>> {
        self.bound_methods()
            .as_ref()
            .and_then(|cache| cache.get(id))
    }

    pub fn has_own_dynamic_property(self, name: &Multiname<'gc>) -> bool {
        if name.valid_dynamic_name() {
            if let Some(name) = name.local_name() {
                let key = maybe_int_property(name);
                return self.values().contains_key(&key);
            }
        }
        false
    }

    pub fn has_own_property(self, name: &Multiname<'gc>) -> bool {
        self.vtable().has_trait(name) || self.has_own_dynamic_property(name)
    }

    pub fn proto(self) -> Option<Object<'gc>> {
        self.0.proto.get()
    }

    pub fn set_proto(&self, mc: &Mutation<'gc>, proto: Object<'gc>) {
        unlock!(Gc::write(mc, self.0), ScriptObjectData, proto).set(Some(proto));
    }

    pub fn get_next_enumerant(self, last_index: u32) -> u32 {
        self.values()
            .next(last_index as usize)
            .map(|val| val as u32)
            .unwrap_or(0)
    }

    pub fn get_enumerant_name(self, index: u32) -> Option<Value<'gc>> {
        self.values().key_at(index as usize).map(|key| match key {
            DynamicKey::String(name) => Value::String(*name),
            DynamicKey::Object(obj) => Value::Object(*obj),
            DynamicKey::Uint(val) => Value::Number(*val as f64),
        })
    }

    pub fn property_is_enumerable(self, name: AvmString<'gc>) -> bool {
        let key = maybe_int_property(name);
        self.values().get(&key).is_some_and(|prop| prop.enumerable)
    }

    pub fn set_local_property_is_enumerable(
        self,
        mc: &Mutation<'gc>,
        name: AvmString<'gc>,
        is_enumerable: bool,
    ) {
        let key = maybe_int_property(name);
        self.values_mut(mc).set_enumerable(&key, is_enumerable);
    }

    /// Install a method into the object.
    pub fn install_bound_method(
        self,
        mc: &Mutation<'gc>,
        disp_id: usize,
        function: FunctionObject<'gc>,
    ) {
        self.bound_methods_mut(mc)
            .get_or_insert_with(|| Box::new(BoundMethodCache::default()))
            .insert(disp_id, function);
    }

    /// Get the `Class` for this object.
    pub fn instance_class(self) -> Class<'gc> {
        self.0.instance_class
    }

    /// Get the vtable for this object, if it has one.
    pub fn vtable(self) -> VTable<'gc> {
        self.0.vtable.get()
    }

    pub fn is_sealed(self) -> bool {
        self.instance_class().is_sealed()
    }

    pub fn set_vtable(&self, mc: &Mutation<'gc>, vtable: VTable<'gc>) {
        // Make sure both vtables have the same number of slots
        assert_eq!(self.vtable().slot_count(), vtable.slot_count());

        let write = Gc::write(mc, self.0);
        SlotStorage::remap(
            field!(write, ScriptObjectData, slots),
            self.vtable(),
            vtable,
        );
        unlock!(write, ScriptObjectData, vtable).set(vtable);
    }

    pub fn class_name(self) -> QName<'gc> {
        self.instance_class().name()
    }
}

impl Debug for ScriptObject<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> Result<(), std::fmt::Error> {
        f.debug_struct("ScriptObject")
            .field("name", &ScriptObjectWrapper(self.0).class_name())
            .field("ptr", &Gc::as_ptr(self.0))
            .finish()
    }
}

/// General-purpose function for looking up dynamic properties on an object. This
/// is used in `ScriptObject::get_property_local`, `Value::get_property`,
/// `Value::call_property`, and `VectorObject::get_property_local`. This method
/// returns `None` when the property is found on neither the local values nor
/// the prototype.
pub fn get_dynamic_property<'gc>(
    activation: &mut Activation<'_, 'gc>,
    multiname: &Multiname<'gc>,
    local_values: Option<&DynamicMap<DynamicKey<'gc>, Value<'gc>>>,
    prototype: Option<Object<'gc>>,
    instance_class: Class<'gc>,
) -> Result<Option<Value<'gc>>, Error<'gc>> {
    if !multiname.valid_dynamic_name() {
        let error_code = if multiname.has_multiple_ns() {
            error::ReferenceErrorCode::InvalidNsRead
        } else {
            error::ReferenceErrorCode::InvalidRead
        };

        return Err(error::make_reference_error(
            activation,
            error_code,
            multiname,
            instance_class,
        ));
    }

    let Some(local_name) = multiname.local_name() else {
        // This happens for wildcard (*) multinames - they have name: `None`.
        // Flash throws #1081 for wildcards on objects, #1069 for primitives.
        // `local_values` is always `Some` for object lookups and always `None` for primitive lookups
        let error_code = if local_values.is_some() {
            error::ReferenceErrorCode::InvalidNsRead
        } else {
            error::ReferenceErrorCode::InvalidRead
        };

        return Err(error::make_reference_error(
            activation,
            error_code,
            multiname,
            instance_class,
        ));
    };

    // Unbelievably cursed special case in avmplus:
    // https://github.com/adobe/avmplus/blob/858d034a3bd3a54d9b70909386435cf4aec81d21/core/ScriptObject.cpp#L195-L199
    let key = maybe_int_property(local_name);

    if let Some(values) = local_values {
        let value = values.get(&key);

        if let Some(value) = value {
            return Ok(Some(value.value));
        }
    }

    // follow the prototype chain
    let mut proto = prototype;
    while let Some(this_proto) = proto {
        // First search dynamic properties
        let obj = this_proto.base();
        let values = obj.values();
        let value = values.get(&key);

        if let Some(value) = value {
            return Ok(Some(value.value));
        }

        // Special-case: `Array.prototype` is an instance of `Array`, so to make
        // sure that property lookups work correctly it, also check dynamic
        // array elements (if this prototype is an `Array`).
        //
        // This special-case doesn't apply to anything else (e.g. Vector elements).
        if let Some(array) = this_proto.as_array_object() {
            if let Some(index) = ArrayObject::as_array_index(&local_name) {
                if let Some(value) = array.get_index_property(index) {
                    return Ok(Some(value));
                }
            }
        }

        proto = this_proto.proto();
    }

    Ok(None)
}

#[cfg(test)]
mod bound_method_tests {
    use super::*;
    use crate::avm2::{Activation, FunctionArgs};
    use crate::player::PlayerBuilder;

    #[test]
    fn cache_preserves_closures_across_density_changes_and_large_ids() {
        let player = PlayerBuilder::new().build();
        player
            .lock()
            .unwrap()
            .mutate_with_update_context(|context| {
                let sprite = context.avm2.classes().sprite;
                let mut activation = Activation::from_nothing(context);
                let name = AvmString::new_ascii_static(activation.gc(), b"hasEventListener");
                let first = sprite
                    .construct(&mut activation, &[])
                    .unwrap()
                    .get_public_property(name, &mut activation)
                    .unwrap()
                    .as_object()
                    .unwrap()
                    .as_function_object()
                    .unwrap();
                let second = sprite
                    .construct(&mut activation, &[])
                    .unwrap()
                    .get_public_property(name, &mut activation)
                    .unwrap()
                    .as_object()
                    .unwrap()
                    .as_function_object()
                    .unwrap();
                let mut cache = BoundMethodCache::default();
                cache.insert(0, first);
                cache.insert(1, second);
                assert!(matches!(cache, BoundMethodCache::Dense { .. }));
                cache.insert(64, first);
                assert!(matches!(cache, BoundMethodCache::Sparse(_)));
                assert_eq!(cache.get(0).map(Object::from), Some(Object::from(first)));
                assert_eq!(cache.get(1).map(Object::from), Some(Object::from(second)));
                assert_eq!(cache.get(64).map(Object::from), Some(Object::from(first)));
                assert!(cache.get(63).is_none());
                // Out-of-order insertion, replacement and cloning preserve identity.
                cache.insert(32, second);
                cache.insert(1, first);
                assert_eq!(cache.stats().1, 4);
                let mut cloned = cache.clone();
                cloned.insert(1, second);
                assert_eq!(cache.get(1).map(Object::from), Some(Object::from(first)));
                assert_eq!(cloned.get(1).map(Object::from), Some(Object::from(second)));
                for id in (2..64).rev() {
                    if id != 32 {
                        cache.insert(id, second);
                    }
                }
                assert!(matches!(cache, BoundMethodCache::Dense { .. }));
                assert_eq!(cache.stats().1, 65);
                assert_eq!(cache.get(0).map(Object::from), Some(Object::from(first)));
                assert_eq!(cache.get(1).map(Object::from), Some(Object::from(first)));
                assert_eq!(cache.get(64).map(Object::from), Some(Object::from(first)));
                for id in 2..64 {
                    assert_eq!(cache.get(id).map(Object::from), Some(Object::from(second)));
                }
                // A dispatch ID cannot cause an index-sized allocation or overflow.
                cloned.insert(usize::MAX, first);
                assert!(matches!(cloned, BoundMethodCache::Sparse(_)));
                assert_eq!(
                    cloned.get(usize::MAX).map(Object::from),
                    Some(Object::from(first))
                );
                assert_eq!(cloned.get(1).map(Object::from), Some(Object::from(second)));
                assert!(cloned.stats().2 < 1024);
                cache.insert(usize::MAX, second);
                assert!(matches!(cache, BoundMethodCache::Sparse(_)));
                assert_eq!(cache.get(64).map(Object::from), Some(Object::from(first)));
                assert_eq!(
                    cache.get(usize::MAX).map(Object::from),
                    Some(Object::from(second))
                );
            });
    }

    #[test]
    fn bound_method_identity_is_stable_and_event_listener_can_be_removed() {
        let player = PlayerBuilder::new().build();
        player
            .lock()
            .unwrap()
            .mutate_with_update_context(|context| {
                let sprite = context.avm2.classes().sprite;
                let mut activation = Activation::from_nothing(context);
                let first = sprite.construct(&mut activation, &[]).unwrap();
                let second = sprite.construct(&mut activation, &[]).unwrap();
                let name = AvmString::new_ascii_static(activation.gc(), b"hasEventListener");
                let callback = first.get_public_property(name, &mut activation).unwrap();
                let repeated = first.get_public_property(name, &mut activation).unwrap();
                let other = second.get_public_property(name, &mut activation).unwrap();
                assert_eq!(callback.as_object(), repeated.as_object());
                assert_ne!(callback.as_object(), other.as_object());
                let event = Value::from(AvmString::new_ascii_static(activation.gc(), b"cacheTest"));
                let add = AvmString::new_ascii_static(activation.gc(), b"addEventListener");
                first
                    .call_public_property(
                        add,
                        FunctionArgs::from_slice(&[event, callback]),
                        &mut activation,
                    )
                    .unwrap();
                let has = first
                    .call_public_property(name, FunctionArgs::from_slice(&[event]), &mut activation)
                    .unwrap();
                assert!(matches!(has, Value::Bool(true)));
                // The closure stays bound to `first` even with a different supplied receiver.
                let bound_has = callback
                    .call(&mut activation, second, FunctionArgs::from_slice(&[event]))
                    .unwrap();
                assert!(matches!(bound_has, Value::Bool(true)));
                let remove = AvmString::new_ascii_static(activation.gc(), b"removeEventListener");
                first
                    .call_public_property(
                        remove,
                        FunctionArgs::from_slice(&[event, repeated]),
                        &mut activation,
                    )
                    .unwrap();
                let has = first
                    .call_public_property(name, FunctionArgs::from_slice(&[event]), &mut activation)
                    .unwrap();
                assert!(matches!(has, Value::Bool(false)));
            });
    }
}
