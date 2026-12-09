//! Plain JavaScript objects: string-keyed property tables shared by reference.

use std::collections::HashSet;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use super::{Function, WeakFunction};
use crate::{HostFunction, JsResult, Value};

/// A thread-safe host getter for a JavaScript object property.
pub type HostGetter = Arc<dyn Fn() -> JsResult<Value> + Send + Sync>;
/// A thread-safe host setter for a JavaScript object property.
pub type HostSetter = Arc<dyn Fn(Value) -> JsResult<()> + Send + Sync>;
/// A thread-safe host hook for a dynamic JavaScript property read.
pub type HostPropertyGetter = Arc<dyn Fn(&str) -> JsResult<Option<Value>> + Send + Sync>;
/// A thread-safe host hook for a dynamic JavaScript property write.
pub type HostPropertySetter = Arc<dyn Fn(&str, Value) -> JsResult<bool> + Send + Sync>;
/// A thread-safe host hook for dynamic JavaScript property names.
pub type HostPropertyKeys = Arc<dyn Fn() -> JsResult<Vec<String>> + Send + Sync>;
/// A thread-safe host hook for deleting a dynamic JavaScript property.
///
/// `Ok(Some(deleted))` completes the deletion: `deleted` is the value of the
/// `delete` expression. `Ok(None)` leaves deletion to the ordinary
/// own-property rules.
pub type HostPropertyDeleter = Arc<dyn Fn(&str) -> JsResult<Option<bool>> + Send + Sync>;

type ScriptAccessor = (String, Option<Function>, Option<Function>);

/// A JavaScript object value: a table of owned string keys to owned values.
///
/// `Object` is a handle. Cloning it is cheap and yields another reference to
/// the same properties, so a property set through one clone is visible
/// through every other, exactly as when a script copies an object reference.
/// Clones compare equal with `==` and `===`; separately created objects
/// never do, even with identical properties.
///
/// Data properties and host accessors are kept in insertion order. Data
/// properties are writable unless defined with [`Object::set_read_only`], or
/// replaceable when defined with [`Object::set_replaceable_read_only`].
/// Accessor properties run their host callbacks without holding object locks.
/// Because the table is shared, methods take `&self` and lock it internally;
/// the lock is never held while script code runs.
///
/// An object may have a prototype object. [`Object::get`] falls back to the
/// prototype chain when an object has no such own property, while
/// [`Object::set`] always writes an own property, so a write through an
/// instance shadows the prototype instead of changing it. Scripts create
/// prototypes with `class`, `new`, and `Object.create`; [`Object::new`] makes an
/// object with none.
///
/// A class prototype reaches its class through `constructor` without owning
/// it, so a class and its prototype do not keep each other alive. The link is
/// not an own property: it is not listed by [`Object::keys`], and it reads as
/// missing once the class has been dropped.
///
/// An object without an explicit prototype (from [`Object::new`]) reads
/// missing properties from the shared `Object.prototype`, unless it was
/// created with [`Object::with_null_prototype`] or its prototype was set to
/// `None`. Properties carry writable, enumerable, and configurable
/// attributes, and may be script accessors (`Object.defineProperty`).
///
/// Limitations: symbol keys are encoded as reserved `@@...` string keys, and
/// attribute enforcement is partial (see `Object.defineProperty`). As with
/// functions, there is no garbage
/// collector, so an object that refers to itself (directly or through other
/// objects) is never freed.
#[derive(Clone, Default)]
pub struct Object(Arc<ObjectData>);

#[derive(Default)]
struct ObjectData {
    array_buffer: Option<Arc<Mutex<Vec<u8>>>>,
    uint8_view: Option<(Object, std::ops::Range<usize>)>,
    regexp: Mutex<Option<Arc<super::regexp::RegExpData>>>,
    properties: Mutex<Vec<(String, Value)>>,
    accessors: Mutex<Vec<(String, HostGetter, Option<HostSetter>)>>,
    script_accessors: Mutex<Vec<ScriptAccessor>>,
    read_only_properties: Mutex<HashSet<String>>,
    replaceable_properties: Mutex<HashSet<String>>,
    prototype: Mutex<Option<Object>>,
    constructor: Mutex<Option<WeakFunction>>,
    property_getter: Mutex<Option<HostPropertyGetter>>,
    property_setter: Mutex<Option<HostPropertySetter>>,
    property_keys: Mutex<Option<HostPropertyKeys>>,
    property_deleter: Mutex<Option<HostPropertyDeleter>>,
    /// For the object a `catch` clause receives for an engine error: the
    /// error itself, restored if the object is thrown again unchanged.
    origin: Mutex<Option<crate::JsError>>,
    /// Own property names that `Object.keys`, `for-in`, and spreading skip.
    non_enumerable: Mutex<HashSet<String>>,
    /// Own property names that `delete` and `Object.defineProperty` may not
    /// remove or redefine.
    non_configurable: Mutex<HashSet<String>>,
    /// Shape flags: an explicit `null` prototype and non-extensibility.
    flags: Mutex<ObjectFlags>,
    /// Native state of built-in objects such as promises, maps, and sets.
    internal: Mutex<Option<Arc<dyn std::any::Any + Send + Sync>>>,
    /// Per-instance host methods moved off the object by
    /// [`Object::hoist_host_methods`], so prototype forwarders can find them.
    host_methods: Mutex<Option<Arc<std::collections::HashMap<String, Function>>>>,
}

/// Object-wide attributes that are not tied to one property.
#[derive(Default, Clone, Copy)]
struct ObjectFlags {
    /// The prototype was set to `null` explicitly (`Object.create(null)`),
    /// so property reads do not fall back to `Object.prototype`.
    null_prototype: bool,
    /// `Object.preventExtensions`, `seal`, or `freeze` was applied: new own
    /// properties are silently ignored.
    non_extensible: bool,
}

/// A non-owning reference to an [`Object`], used to break reference cycles.
#[derive(Clone)]
pub struct WeakObject(Weak<ObjectData>);

impl WeakObject {
    /// Returns the object if something else still keeps it alive.
    /// Returns the object if another strong handle still keeps it alive.
    pub fn upgrade(&self) -> Option<Object> {
        self.0.upgrade().map(Object)
    }
}

impl Object {
    /// Moves owned bytes into a fixed-length JavaScript `ArrayBuffer`.
    ///
    /// The returned object supports `byteLength`, `slice()`, and bounded
    /// views through `new Uint8Array(buffer, offset, length)`. Resizing and
    /// transferring are not supported.
    pub fn from_array_buffer_bytes(bytes: Vec<u8>) -> Self {
        let length = bytes.len();
        let object = Self(Arc::new(ObjectData {
            array_buffer: Some(Arc::new(Mutex::new(bytes))),
            prototype: Mutex::new(Some(super::builtins::array_buffer_prototype())),
            ..ObjectData::default()
        }));
        object.set_read_only("byteLength", Value::Number(length as f64));
        object
    }

    pub(super) fn array_buffer_bytes(&self) -> Option<&Arc<Mutex<Vec<u8>>>> {
        self.0.array_buffer.as_ref()
    }

    pub(super) fn is_uint8_view(&self) -> bool {
        self.0.uint8_view.is_some()
    }

    pub(super) fn from_uint8_view(
        prototype: Object,
        buffer: Object,
        range: std::ops::Range<usize>,
    ) -> Self {
        Self(Arc::new(ObjectData {
            uint8_view: Some((buffer, range)),
            prototype: Mutex::new(Some(prototype)),
            ..ObjectData::default()
        }))
    }

    /// Copies the bytes of a branded JavaScript `ArrayBuffer` or the portion
    /// covered by a `Uint8Array` view. Returns `None` for other objects.
    pub fn copy_buffer_source_bytes(&self) -> Option<Vec<u8>> {
        if let Some(bytes) = self.array_buffer_bytes() {
            return Some(bytes.lock().unwrap().clone());
        }
        let (buffer, range) = self.0.uint8_view.as_ref()?;
        let bytes = buffer.array_buffer_bytes()?.lock().unwrap();
        Some(bytes[range.clone()].to_vec())
    }

    pub(crate) fn regexp_data(&self) -> Option<Arc<super::regexp::RegExpData>> {
        self.0
            .regexp
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn set_regexp_data(&self, data: Arc<super::regexp::RegExpData>) {
        *self.0.regexp.lock().unwrap_or_else(PoisonError::into_inner) = Some(data);
    }

    /// Creates an empty object with a new identity and no prototype.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an empty object whose prototype is `prototype`.
    pub fn with_prototype(prototype: Option<Object>) -> Self {
        let object = Self::new();
        *object.prototype_slot() = prototype;
        object
    }

    /// Attaches native state to a built-in or host object, replacing any
    /// previous state.
    ///
    /// The object owns `state`. Built-ins use this slot for promises, maps,
    /// and sets; host bindings may use it for the Rust state behind a
    /// platform object (for example an observer's callback and records) and
    /// read it back with [`Object::internal`] from prototype methods that
    /// receive the object as `this`.
    pub fn set_internal<T: std::any::Any + Send + Sync>(&self, state: Arc<T>) {
        *self
            .0
            .internal
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(state);
    }

    /// The native state of type `T` attached with [`Object::set_internal`],
    /// or `None` when there is none or it has another type.
    pub fn internal<T: std::any::Any + Send + Sync>(&self) -> Option<Arc<T>> {
        let state = self
            .0
            .internal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()?;
        state.downcast::<T>().ok()
    }

    /// Moves the object's own host-function methods into a hidden
    /// per-object method table and returns their names in insertion order.
    ///
    /// Host bindings build platform objects with per-instance closures
    /// (`object.set_method(...)`). Hoisting removes those own properties so a
    /// shared prototype can expose one forwarding method per name instead:
    /// the forwarder looks up [`Object::host_method`] on its `this` value.
    /// That makes `Interface.prototype.method` real, and lets scripts patch
    /// the prototype method and still reach the original through
    /// `original.apply(this, arguments)`.
    ///
    /// Only writable data properties holding unbound host functions move;
    /// script functions, accessors, and read-only methods stay own
    /// properties. Calling this again merges newly added host methods into
    /// the existing table.
    pub fn hoist_host_methods(&self) -> Vec<String> {
        let read_only = self
            .0
            .read_only_properties
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let mut moved = Vec::new();
        {
            let mut properties = self.properties();
            properties.retain(|(name, value)| match value {
                Value::Function(function)
                    if function.is_unbound_host() && !read_only.contains(name) =>
                {
                    moved.push((name.clone(), function.clone()));
                    false
                }
                _ => true,
            });
        }
        if moved.is_empty() {
            return Vec::new();
        }
        let names = moved.iter().map(|(name, _)| name.clone()).collect();
        let mut slot = self
            .0
            .host_methods
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut table = slot.as_deref().cloned().unwrap_or_default();
        table.extend(moved);
        *slot = Some(Arc::new(table));
        names
    }

    /// The host method named `name` that [`Object::hoist_host_methods`]
    /// moved off this object, if any.
    pub fn host_method(&self, name: &str) -> Option<Function> {
        self.0
            .host_methods
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .and_then(|table| table.get(name).cloned())
    }

    /// Records the engine error this object was made from.
    pub(crate) fn set_origin(&self, error: crate::JsError) {
        *self.0.origin.lock().unwrap_or_else(PoisonError::into_inner) = Some(error);
    }

    /// Returns the engine error this object was made from, if any.
    pub(crate) fn origin(&self) -> Option<crate::JsError> {
        self.0
            .origin
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn properties(&self) -> MutexGuard<'_, Vec<(String, Value)>> {
        // Nothing panics while holding the lock, so a poisoned table is
        // still consistent.
        self.0
            .properties
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns a non-owning reference to this object.
    /// Creates a non-owning reference to this object.
    pub fn downgrade(&self) -> WeakObject {
        WeakObject(Arc::downgrade(&self.0))
    }

    /// Records the class this object is the prototype of, without owning it.
    pub(crate) fn set_constructor(&self, constructor: &Function) {
        *self
            .0
            .constructor
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(constructor.downgrade());
    }

    fn prototype_slot(&self) -> MutexGuard<'_, Option<Object>> {
        self.0
            .prototype
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns the object's prototype, or `None` if it has none.
    pub fn prototype(&self) -> Option<Object> {
        self.prototype_slot().clone()
    }

    /// Replaces the object's prototype, returning `false` and changing
    /// nothing if that would make the prototype chain a cycle.
    ///
    /// `None` makes this a null-prototype object, like
    /// `Object.setPrototypeOf(object, null)`: reads no longer fall back to
    /// `Object.prototype`.
    pub fn set_prototype(&self, prototype: Option<Object>) -> bool {
        let mut link = prototype.clone();
        while let Some(object) = link {
            if object == *self {
                return false;
            }
            link = object.prototype();
        }
        self.flags().null_prototype = prototype.is_none();
        *self.prototype_slot() = prototype;
        true
    }

    fn flags(&self) -> MutexGuard<'_, ObjectFlags> {
        self.0.flags.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Creates an empty object whose prototype is `null`, as
    /// `Object.create(null)` does. Reads of missing properties do not fall
    /// back to `Object.prototype`.
    pub fn with_null_prototype() -> Self {
        let object = Self::new();
        object.flags().null_prototype = true;
        object
    }

    /// Whether the prototype was explicitly set to `null`.
    pub(crate) fn has_null_prototype(&self) -> bool {
        self.flags().null_prototype
    }

    /// Whether new own properties may be added (`Object.isExtensible`).
    pub fn is_extensible(&self) -> bool {
        !self.flags().non_extensible
    }

    /// Stops new own properties from being added, as
    /// `Object.preventExtensions` does. Existing properties stay writable and
    /// deletable; later attempts to add a property are silently ignored.
    pub fn prevent_extensions(&self) {
        self.flags().non_extensible = true;
    }

    /// Marks the own property `key` as enumerable or not. Non-enumerable
    /// properties stay readable but are skipped by [`Object::enumerable_keys`]
    /// (and so by `Object.keys`, `for-in`, and object spread).
    pub fn set_enumerable(&self, key: &str, enumerable: bool) {
        let mut set = self
            .0
            .non_enumerable
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if enumerable {
            set.remove(key);
        } else {
            set.insert(key.to_owned());
        }
    }

    /// Whether the own property `key` is enumerable. Missing properties
    /// report `true`; callers check existence separately.
    pub fn is_enumerable(&self, key: &str) -> bool {
        !self
            .0
            .non_enumerable
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(key)
    }

    /// Marks the own property `key` as configurable or not. A
    /// non-configurable property cannot be deleted.
    pub fn set_configurable(&self, key: &str, configurable: bool) {
        let mut set = self
            .0
            .non_configurable
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if configurable {
            set.remove(key);
        } else {
            set.insert(key.to_owned());
        }
    }

    /// Whether the own property `key` is configurable (deletable). Missing
    /// properties report `true`.
    pub fn is_configurable(&self, key: &str) -> bool {
        !self
            .0
            .non_configurable
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(key)
    }

    /// Whether the own data property `key` is read-only.
    pub fn is_read_only(&self, key: &str) -> bool {
        self.0
            .read_only_properties
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(key)
    }

    /// Makes the own data property `key` writable or read-only without
    /// changing its value.
    pub fn set_writable(&self, key: &str, writable: bool) {
        let mut set = self
            .0
            .read_only_properties
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if writable {
            set.remove(key);
        } else {
            set.insert(key.to_owned());
        }
        self.0
            .replaceable_properties
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key);
    }

    /// Returns a clone of the value stored under `key`, looking first at the
    /// object's own properties and then along its prototype chain, or `None`
    /// if no object on the chain has the property.
    /// Host getter failures are suppressed here; use [`Object::get_property`]
    /// when the caller needs those errors.
    pub fn get(&self, key: &str) -> Option<Value> {
        self.get_property(key).ok().flatten()
    }

    /// Reads a property, invoking a host accessor when one is defined.
    ///
    /// Unlike [`Object::get`], this method can return errors produced by a
    /// host getter or a script getter. The JavaScript runtime uses it for
    /// script property reads. When the prototype chain ends without an
    /// explicit `null` prototype, the shared `Object.prototype` is consulted
    /// last, so `({}).hasOwnProperty` resolves.
    pub fn get_property(&self, key: &str) -> JsResult<Option<Value>> {
        self.get_property_with_receiver(key, &Value::Object(self.clone()))
    }

    /// Like [`Object::get_property`], but runs script getters with
    /// `receiver` as `this` (the value the property was read from).
    pub(crate) fn get_property_with_receiver(
        &self,
        key: &str,
        receiver: &Value,
    ) -> JsResult<Option<Value>> {
        let mut current = self.clone();
        loop {
            if let Some(value) = current.get_own_with_receiver(key, receiver)? {
                return Ok(Some(value));
            }
            current = match current.prototype() {
                Some(prototype) => prototype,
                None => {
                    if current.has_null_prototype() {
                        return Ok(None);
                    }
                    let object_prototype = super::intrinsics::object_prototype();
                    if current == object_prototype {
                        return Ok(None);
                    }
                    object_prototype
                }
            };
        }
    }

    /// Reads only an own property (data, host accessor, script accessor, or
    /// host hook), running getters with `receiver` as `this`.
    pub(crate) fn get_own_with_receiver(
        &self,
        key: &str,
        receiver: &Value,
    ) -> JsResult<Option<Value>> {
        let accessor = self
            .0
            .accessors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|(name, _, _)| name == key)
            .map(|(_, getter, _)| Arc::clone(getter));
        if let Some(getter) = accessor {
            return getter().map(Some);
        }
        if let Some(value) = self.get_own(key) {
            return Ok(Some(value));
        }
        if let Some((getter, _)) = self.own_script_accessor(key) {
            return match getter {
                Some(getter) => {
                    super::intrinsics::call_function(&getter, receiver.clone(), &[]).map(Some)
                }
                None => Ok(Some(Value::Undefined)),
            };
        }
        if let Some(getter) = self
            .0
            .property_getter
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            && let Some(value) = getter(key)?
        {
            return Ok(Some(value));
        }
        Ok(None)
    }

    /// The own host getter/setter pair stored under `key`, if any.
    pub(crate) fn own_host_accessor(&self, key: &str) -> Option<(HostGetter, Option<HostSetter>)> {
        self.0
            .accessors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|(name, _, _)| name == key)
            .map(|(_, getter, setter)| (Arc::clone(getter), setter.clone()))
    }

    /// The own script getter/setter pair stored under `key`, if any.
    pub(crate) fn own_script_accessor(
        &self,
        key: &str,
    ) -> Option<(Option<Function>, Option<Function>)> {
        self.0
            .script_accessors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|(name, _, _)| name == key)
            .map(|(_, getter, setter)| (getter.clone(), setter.clone()))
    }

    /// Removes an own script accessor named `key`, if any.
    pub(crate) fn remove_script_accessor(&self, key: &str) {
        self.0
            .script_accessors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(name, _, _)| name != key);
    }

    /// Replaces any own property named `key` with a script accessor pair,
    /// as `Object.defineProperty` with `get`/`set` does.
    pub(crate) fn replace_with_script_accessor(
        &self,
        key: &str,
        getter: Option<Function>,
        setter: Option<Function>,
    ) {
        self.remove(key);
        self.0
            .read_only_properties
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key);
        let mut accessors = self
            .0
            .script_accessors
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        accessors.retain(|(name, _, _)| name != key);
        accessors.push((key.to_owned(), getter, setter));
    }

    /// Defines a host-backed property getter and optional setter.
    ///
    /// Host callbacks run without holding the object's property locks. A
    /// setter error is propagated to the JavaScript assignment expression.
    pub fn define_accessor(
        &self,
        name: impl Into<String>,
        getter: HostGetter,
        setter: Option<HostSetter>,
    ) {
        let name = name.into();
        self.set_own_accessor(name, getter, setter);
    }

    /// Installs a bytecode getter or setter. The VM invokes these with the
    /// object as `this`; the object layer only stores the callable pair.
    /// Defines (or replaces) an accessor property `key` whose getter and
    /// setter are functions run with the object the property was accessed
    /// through as `this`, like an accessor made by `Object.defineProperty`.
    ///
    /// Unlike [`Object::define_accessor`], whose host callbacks receive no
    /// receiver, this suits accessors on a shared prototype: host functions
    /// read the instance with [`crate::runtime::host_this`]. The property is
    /// non-enumerable, as Web IDL attributes are.
    pub fn define_receiver_accessor(
        &self,
        key: &str,
        getter: Option<Function>,
        setter: Option<Function>,
    ) {
        self.replace_with_script_accessor(key, getter, setter);
        self.set_enumerable(key, false);
    }

    pub(crate) fn define_script_accessor(
        &self,
        name: impl Into<String>,
        getter: Option<Function>,
        setter: Option<Function>,
    ) {
        let name = name.into();
        let mut accessors = self.0.script_accessors.lock().unwrap();
        if let Some((_, old_getter, old_setter)) =
            accessors.iter_mut().find(|(key, _, _)| key == &name)
        {
            if getter.is_some() {
                *old_getter = getter;
            }
            if setter.is_some() {
                *old_setter = setter;
            }
        } else {
            accessors.push((name, getter, setter));
        }
    }

    pub(crate) fn script_getter(&self, key: &str) -> Option<Function> {
        let mut current = self.clone();
        loop {
            if let Some((_, getter, _)) = current
                .0
                .script_accessors
                .lock()
                .unwrap()
                .iter()
                .find(|(name, _, _)| name == key)
            {
                return getter.clone();
            }
            current = current.prototype()?;
        }
    }

    pub(crate) fn script_setter(&self, key: &str) -> Option<Function> {
        let mut current = self.clone();
        loop {
            if let Some((_, _, setter)) = current
                .0
                .script_accessors
                .lock()
                .unwrap()
                .iter()
                .find(|(name, _, _)| name == key)
            {
                return setter.clone();
            }
            current = current.prototype()?;
        }
    }

    fn set_own_accessor(&self, name: String, getter: HostGetter, setter: Option<HostSetter>) {
        let mut accessors = self
            .0
            .accessors
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((_, old_getter, old_setter)) =
            accessors.iter_mut().find(|(key, _, _)| key == &name)
        {
            *old_getter = getter;
            *old_setter = setter;
        } else {
            accessors.push((name, getter, setter));
        }
    }

    /// Reads an own property, running an own host getter when one is
    /// defined. Unlike [`Object::get_property`], the prototype chain is not
    /// consulted. A getter error reads as missing.
    pub(crate) fn get_own_or_accessor(&self, key: &str) -> Option<Value> {
        let getter = self
            .0
            .accessors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|(name, _, _)| name == key)
            .map(|(_, getter, _)| Arc::clone(getter));
        match getter {
            Some(getter) => getter().ok(),
            None => self.get_own(key),
        }
    }

    /// Assigns a property, invoking a host setter or script setter when one
    /// is defined on the object or inherited from its prototype chain.
    pub fn set_property(&self, key: impl Into<String>, value: Value) -> JsResult<()> {
        let key = key.into();
        let accessor = self
            .0
            .accessors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|(name, _, _)| name == &key)
            .map(|(_, _, setter)| setter.clone());
        if let Some(setter) = accessor {
            return match setter {
                Some(setter) => setter(value),
                None => Ok(()),
            };
        }
        // An own data property is simply replaced; otherwise a setter or a
        // non-writable data property found along the chain takes precedence.
        if self.get_own(&key).is_none() {
            let mut current = Some(self.clone());
            while let Some(object) = current {
                if let Some((_, setter)) = object.own_script_accessor(&key) {
                    if let Some(setter) = setter {
                        super::intrinsics::call_function(
                            &setter,
                            Value::Object(self.clone()),
                            &[value],
                        )?;
                    }
                    return Ok(());
                }
                if object != *self
                    && object
                        .0
                        .read_only_properties
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .contains(&key)
                {
                    return Ok(());
                }
                if object != *self && object.get_own(&key).is_some() {
                    break;
                }
                current = match object.prototype() {
                    Some(prototype) => Some(prototype),
                    None if object.has_null_prototype() => None,
                    None => {
                        let object_prototype = super::intrinsics::object_prototype();
                        (object != object_prototype).then_some(object_prototype)
                    }
                };
            }
        }
        if !self.contains_key(&key)
            && let Some(setter) = self
                .0
                .property_setter
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
            && setter(&key, value.clone())?
        {
            return Ok(());
        }
        self.set(key, value);
        Ok(())
    }

    /// Installs hooks for properties backed by an external host object.
    pub fn set_property_hooks(
        &self,
        getter: HostPropertyGetter,
        setter: HostPropertySetter,
        keys: HostPropertyKeys,
    ) {
        *self
            .0
            .property_getter
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(getter);
        *self
            .0
            .property_setter
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(setter);
        *self
            .0
            .property_keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(keys);
    }

    /// Installs a hook that runs before ordinary own-property deletion.
    ///
    /// The hook can remove host-backed state, such as a `data-*` attribute
    /// behind `Element.dataset`, and report whether `delete` succeeded.
    /// Returning `Ok(None)` from the hook keeps the default deletion rules.
    pub fn set_property_deleter(&self, deleter: HostPropertyDeleter) {
        *self
            .0
            .property_deleter
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(deleter);
    }

    /// Returns a clone of the value stored under `key` on this object
    /// itself, ignoring the prototype chain.
    pub fn get_own(&self, key: &str) -> Option<Value> {
        let own = self
            .properties()
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone());
        if own.is_none() && key == "constructor" {
            let link = self
                .0
                .constructor
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            return link.and_then(|link| link.upgrade()).map(Value::Function);
        }
        own
    }

    /// Stores `value` under `key` as an own property, replacing any existing
    /// own value in place or appending a new property at the end of the
    /// insertion order. The prototype chain is never modified.
    pub fn set(&self, key: impl Into<String>, value: Value) {
        let key = key.into();
        let mut properties = self.properties();
        let is_replaceable = self
            .0
            .replaceable_properties
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&key);
        if is_replaceable {
            self.0
                .read_only_properties
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&key);
        } else if self
            .0
            .read_only_properties
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&key)
        {
            return;
        }
        match properties.iter_mut().find(|(name, _)| *name == key) {
            Some((_, existing)) => *existing = value,
            None if self.flags().non_extensible => {}
            None => properties.push((key, value)),
        }
    }

    /// Defines a non-writable own data property under `key`, replacing any
    /// existing own value in place or appending a new property at the end of
    /// the insertion order. Later calls to [`Object::set`] leave this value
    /// unchanged. JavaScript strict-mode assignment errors are not modeled.
    pub fn set_read_only(&self, key: impl Into<String>, value: Value) {
        let key = key.into();
        let mut properties = self.properties();
        match properties.iter_mut().find(|(name, _)| *name == key) {
            Some((_, existing)) => *existing = value,
            None => properties.push((key.clone(), value)),
        }
        self.0
            .read_only_properties
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key);
    }

    /// Updates a non-replaceable read-only host property without making it
    /// writable to scripts. Returns `false` when `key` is not a read-only
    /// property or when it has been replaced by script-visible state.
    pub fn update_read_only(&self, key: &str, value: Value) -> bool {
        if self
            .0
            .read_only_properties
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(key)
        {
            let mut properties = self.properties();
            if let Some((_, current)) = properties.iter_mut().find(|(name, _)| name == key) {
                *current = value;
                return true;
            }
        }
        false
    }

    /// Defines a read-only host attribute that scripts may replace by
    /// assigning an own property with the same name.
    ///
    /// This models Web IDL's `[Replaceable] readonly` attributes. Subsequent
    /// calls to [`Object::set`] replace the host value with an ordinary
    /// writable property, after which [`Object::update_replaceable_read_only`]
    /// leaves the script's replacement intact.
    pub fn set_replaceable_read_only(&self, key: impl Into<String>, value: Value) {
        let key = key.into();
        self.set_read_only(key.clone(), value);
        self.0
            .replaceable_properties
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key);
    }

    /// Updates a host value previously defined with
    /// [`Object::set_replaceable_read_only`], unless script assignment has
    /// replaced that attribute. Returns `false` when an own replacement is
    /// present.
    pub fn update_replaceable_read_only(&self, key: &str, value: Value) -> bool {
        if !self
            .0
            .replaceable_properties
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(key)
        {
            return false;
        }
        let mut properties = self.properties();
        if let Some((_, current)) = properties.iter_mut().find(|(name, _)| name == key) {
            *current = value;
            true
        } else {
            false
        }
    }

    /// Stores a host function under `name` as a method that scripts can call
    /// as `object.name(...)`. When the call goes through a member expression,
    /// the engine binds the object as `this` for that host function.
    pub fn set_method(&self, name: impl Into<String>, function: HostFunction) {
        let name = name.into();
        let function = Function::from_host(name.clone(), function);
        self.set(name, Value::Function(function));
    }

    /// Deletes the own property `key`, if any.
    pub(crate) fn remove(&self, key: &str) {
        self.properties().retain(|(name, _)| name != key);
    }

    /// Deletes an own property the way a script's `delete` does and returns
    /// what the expression evaluates to: `true` when the property is gone
    /// afterwards (including when it never existed), `false` when it is
    /// read-only or a host accessor and was left in place.
    pub(crate) fn delete_own(&self, key: &str) -> JsResult<bool> {
        if let Some(deleter) = self
            .0
            .property_deleter
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            && let Some(deleted) = deleter(key)?
        {
            return Ok(deleted);
        }
        let read_only = self
            .0
            .read_only_properties
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(key);
        let accessor = self
            .0
            .accessors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|(name, _, _)| name == key);
        if read_only || accessor || !self.is_configurable(key) {
            return Ok(false);
        }
        self.remove(key);
        self.remove_script_accessor(key);
        self.set_enumerable(key, true);
        Ok(true)
    }

    /// Returns whether the object itself, not its prototype chain, has a
    /// property named `key`.
    pub fn contains_key(&self, key: &str) -> bool {
        self.properties().iter().any(|(name, _)| name == key)
            || self
                .0
                .accessors
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .any(|(name, _, _)| name == key)
            || self.own_script_accessor(key).is_some()
    }

    /// Returns the own enumerable property names in insertion order: the
    /// names [`Object::keys`] lists minus those marked non-enumerable.
    pub fn enumerable_keys(&self) -> Vec<String> {
        let hidden = self
            .0
            .non_enumerable
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        self.keys()
            .into_iter()
            .filter(|key| !hidden.contains(key))
            .collect()
    }

    /// Returns the own property names in insertion order.
    pub fn keys(&self) -> Vec<String> {
        let mut keys: Vec<_> = self
            .properties()
            .iter()
            .map(|(name, _)| name.clone())
            .collect();
        for (name, _, _) in self
            .0
            .accessors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
        {
            if !keys.contains(name) {
                keys.push(name.clone());
            }
        }
        for (name, _, _) in self
            .0
            .script_accessors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
        {
            if !keys.contains(name) {
                keys.push(name.clone());
            }
        }
        if let Some(property_keys) = self
            .0
            .property_keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            && let Ok(dynamic_keys) = property_keys()
        {
            for name in dynamic_keys {
                if !keys.contains(&name) {
                    keys.push(name);
                }
            }
        }
        keys
    }

    /// Whether this object has host accessors or property hooks, whose
    /// results can only be known by running host code. Never runs any.
    pub(crate) fn has_host_hooks(&self) -> bool {
        fn set<T>(slot: &Mutex<Option<T>>) -> bool {
            slot.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_some()
        }
        !self
            .0
            .accessors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
            || set(&self.0.property_getter)
            || set(&self.0.property_setter)
            || set(&self.0.property_keys)
            || set(&self.0.property_deleter)
    }

    /// Returns the number of own properties.
    pub fn len(&self) -> usize {
        self.keys().len()
    }

    /// Returns whether the object has no own properties.
    pub fn is_empty(&self) -> bool {
        self.keys().is_empty()
    }
}

impl PartialEq for Object {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// Lists only the property names, so objects that refer to themselves do not
/// recurse forever.
impl fmt::Debug for Object {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Object")
            .field("keys", &self.keys())
            .finish()
    }
}

/// The JavaScript string form of a plain object.
impl fmt::Display for Object {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(data) = self.regexp_data() {
            formatter.write_str(&data.display())
        } else {
            formatter.write_str("[object Object]")
        }
    }
}
