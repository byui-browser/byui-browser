//! The `Object` constructor, its static methods, and `Object.prototype`.
//!
//! Property descriptors are supported for data properties (`value`,
//! `writable`, `enumerable`, `configurable`) and accessor properties (`get`,
//! `set`) on objects, arrays, and the own property tables of host and
//! bytecode functions.
//!
//! Limitations:
//! - Redefining a non-configurable property is only rejected when it would
//!   change a read-only value; other attribute changes are applied.
//! - Primitive wrapper objects do not exist: `Object('a')` returns a fresh
//!   empty object, and descriptors of string primitives are synthesized.
//! - `Object.getPrototypeOf` of a function is its parent class for a derived
//!   class (`class B extends A`) and `Function.prototype` otherwise.
//!   `Object.setPrototypeOf` on a function is ignored, so static inheritance
//!   only comes from `extends`.
//! - Symbol-keyed properties are reported by neither `getOwnPropertyNames`
//!   nor `getOwnPropertySymbols` (which always returns an empty array).

use std::sync::{Arc, OnceLock};

use super::array_methods::{array_from_values, iterable_values};
use super::conversions::{is_truthy, to_property_key};
use super::intrinsics::{
    call_function, effective_prototype, get_value_property, object_prototype, set_value_property,
    type_error,
};
use super::{Function, Object, host_this};
use crate::{HostFunction, JsResult, Value};

fn argument(args: &[Value], index: usize) -> Value {
    args.get(index).cloned().unwrap_or(Value::Undefined)
}

/// The property table backing `value`: objects and arrays themselves, and a
/// function's own property table.
fn table(value: &Value) -> Option<Object> {
    match value {
        Value::Object(object) | Value::Array(object) => Some(object.clone()),
        Value::Function(function) => function.property_table(),
        _ => None,
    }
}

/// Whether `value` has an own property named `key`.
pub(crate) fn has_own_property(value: &Value, key: &str) -> bool {
    match value {
        Value::Object(object) | Value::Array(object) => {
            object.contains_key(key)
                || object.get_own(key).is_some()
                || (object.has_host_hooks() && object.keys().iter().any(|name| name == key))
        }
        Value::Function(function) => {
            matches!(key, "name" | "length")
                || function.get_own(key).is_some()
                || function
                    .property_table()
                    .is_some_and(|table| table.contains_key(key))
        }
        Value::String(text) => {
            key == "length"
                || key
                    .parse::<usize>()
                    .is_ok_and(|index| index < text.chars().count() && index.to_string() == key)
        }
        _ => false,
    }
}

/// Whether `key` is an engine-internal key: a symbol key (`@@...`) or a
/// hidden slot (`[[...]]`), which string-keyed reflection never lists.
pub(crate) fn is_internal_key(key: &str) -> bool {
    key.starts_with("@@") || key.starts_with("[[")
}

/// The own property names of `value`, as `Object.getOwnPropertyNames`
/// lists them, optionally only the enumerable ones.
fn own_keys(value: &Value, enumerable_only: bool) -> Vec<String> {
    let mut keys = own_keys_with_internal(value, enumerable_only);
    keys.retain(|key| !is_internal_key(key));
    keys
}

fn own_keys_with_internal(value: &Value, enumerable_only: bool) -> Vec<String> {
    match value {
        Value::Array(array) => {
            let keys = if enumerable_only {
                array.enumerable_keys()
            } else {
                array.keys()
            };
            let mut keys: Vec<String> = keys.into_iter().filter(|key| key != "length").collect();
            if !enumerable_only {
                keys.push("length".into());
            }
            keys
        }
        Value::Object(object) => {
            if enumerable_only {
                object.enumerable_keys()
            } else {
                object.keys()
            }
        }
        Value::Function(function) => {
            let mut keys = function
                .property_table()
                .map(|table| {
                    if enumerable_only {
                        table.enumerable_keys()
                    } else {
                        table.keys()
                    }
                })
                .unwrap_or_default();
            if !enumerable_only {
                for name in ["length", "name"] {
                    if !keys.iter().any(|key| key == name) {
                        keys.insert(0, name.into());
                    }
                }
            }
            keys
        }
        Value::String(text) => {
            let mut keys: Vec<String> = (0..text.chars().count()).map(|i| i.to_string()).collect();
            if !enumerable_only {
                keys.push("length".into());
            }
            keys
        }
        _ => Vec::new(),
    }
}

fn require_object(value: &Value, method: &str) -> JsResult<()> {
    match value {
        Value::Object(_) | Value::Array(_) | Value::Function(_) => Ok(()),
        _ => Err(type_error(&format!("{method} called on non-object"))),
    }
}

/// A field of a property descriptor object, `None` when absent.
fn descriptor_field(descriptor: &Value, name: &str) -> JsResult<Option<Value>> {
    match descriptor {
        Value::Object(object) | Value::Array(object) => object.get_property(name),
        Value::Function(_) => {
            let value = get_value_property(descriptor, name)?;
            Ok((value != Value::Undefined).then_some(value))
        }
        _ => Err(type_error("Property description must be an object")),
    }
}

fn accessor_function(value: Option<Value>, what: &str) -> JsResult<Option<Option<Function>>> {
    match value {
        None => Ok(None),
        Some(Value::Undefined) => Ok(Some(None)),
        Some(Value::Function(function)) => Ok(Some(Some(function))),
        Some(_) => Err(type_error(&format!("{what} must be a function"))),
    }
}

/// `Object.defineProperty(target, key, descriptor)` on any object-like
/// value.
pub(crate) fn define_property(target: &Value, key: &str, descriptor: &Value) -> JsResult<()> {
    require_object(target, "Object.defineProperty")?;
    let Some(object) = table(target) else {
        return Err(type_error("Cannot define properties on this function"));
    };
    let get = accessor_function(descriptor_field(descriptor, "get")?, "Getter")?;
    let set = accessor_function(descriptor_field(descriptor, "set")?, "Setter")?;
    let value = descriptor_field(descriptor, "value")?;
    let writable = descriptor_field(descriptor, "writable")?.map(|v| is_truthy(&v));
    let enumerable = descriptor_field(descriptor, "enumerable")?.map(|v| is_truthy(&v));
    let configurable = descriptor_field(descriptor, "configurable")?.map(|v| is_truthy(&v));
    if (get.is_some() || set.is_some()) && (value.is_some() || writable.is_some()) {
        return Err(type_error(
            "Invalid property descriptor. Cannot both specify accessors and a value or writable attribute",
        ));
    }
    let exists = has_own_property(target, key);
    if !exists && !object.is_extensible() {
        return Err(type_error(&format!(
            "Cannot define property {key}, object is not extensible"
        )));
    }
    if exists && !object.is_configurable(key) && object.is_read_only(key) {
        let changes_value = value.as_ref().is_some_and(|value| {
            object
                .get_own(key)
                .is_none_or(|old| !same_value(&old, value))
        });
        if changes_value || get.is_some() || set.is_some() {
            return Err(type_error(&format!("Cannot redefine property: {key}")));
        }
    }
    if get.is_some() || set.is_some() {
        let (old_get, old_set) = object.own_script_accessor(key).unwrap_or((None, None));
        let getter = get.unwrap_or(old_get);
        let setter = set.unwrap_or(old_set);
        object.replace_with_script_accessor(key, getter, setter);
    } else if object.own_script_accessor(key).is_none() || value.is_some() || writable.is_some() {
        object.remove_script_accessor(key);
        let value = match value {
            Some(value) => value,
            None => object.get_own(key).unwrap_or(Value::Undefined),
        };
        let was_read_only = object.is_read_only(key);
        object.set_writable(key, true);
        let is_array_slot = matches!(target, Value::Array(_));
        if is_array_slot {
            super::array::set_array_property(&object, key, value)?;
        } else {
            object.set(key.to_owned(), value);
        }
        let writable = writable.unwrap_or(exists && !was_read_only);
        object.set_writable(key, writable);
    }
    if let Some(enumerable) = enumerable.or((!exists).then_some(false)) {
        object.set_enumerable(key, enumerable);
    }
    if let Some(configurable) = configurable.or((!exists).then_some(false)) {
        object.set_configurable(key, configurable);
    }
    Ok(())
}

/// `Object.getOwnPropertyDescriptor(target, key)`.
pub(crate) fn own_property_descriptor(target: &Value, key: &str) -> JsResult<Value> {
    if !has_own_property(target, key) {
        return Ok(Value::Undefined);
    }
    let descriptor = Object::new();
    let attribute = |name: &str, value: bool| descriptor.set(name, Value::Boolean(value));
    match target {
        Value::String(_) => {
            descriptor.set("value", get_value_property(target, key)?);
            attribute("writable", false);
            attribute("enumerable", key != "length");
            attribute("configurable", false);
            return Ok(Value::Object(descriptor));
        }
        Value::Function(function)
            if matches!(key, "name" | "length") && function.get_own(key).is_none() =>
        {
            descriptor.set("value", get_value_property(target, key)?);
            attribute("writable", false);
            attribute("enumerable", false);
            attribute("configurable", true);
            return Ok(Value::Object(descriptor));
        }
        _ => {}
    }
    let Some(object) = table(target) else {
        return Ok(Value::Undefined);
    };
    if let Some((getter, setter)) = object.own_script_accessor(key) {
        descriptor.set(
            "get",
            getter.map(Value::Function).unwrap_or(Value::Undefined),
        );
        descriptor.set(
            "set",
            setter.map(Value::Function).unwrap_or(Value::Undefined),
        );
    } else if let Some((getter, setter)) = object.own_host_accessor(key) {
        descriptor.set(
            "get",
            Value::Function(Function::from_host(
                format!("get {key}"),
                Arc::new(move |_| getter()),
            )),
        );
        descriptor.set(
            "set",
            match setter {
                Some(setter) => Value::Function(Function::from_host(
                    format!("set {key}"),
                    Arc::new(move |args| {
                        setter(argument(args, 0))?;
                        Ok(Value::Undefined)
                    }),
                )),
                None => Value::Undefined,
            },
        );
    } else {
        descriptor.set("value", get_value_property(target, key)?);
        attribute(
            "writable",
            !object.is_read_only(key) || object.own_host_accessor(key).is_some(),
        );
    }
    let enumerable =
        object.is_enumerable(key) && !(matches!(target, Value::Array(_)) && key == "length");
    attribute("enumerable", enumerable);
    attribute(
        "configurable",
        object.is_configurable(key) && !(matches!(target, Value::Array(_)) && key == "length"),
    );
    Ok(Value::Object(descriptor))
}

fn define_properties(target: &Value, properties: &Value) -> JsResult<()> {
    for key in own_keys(properties, true) {
        let descriptor = get_value_property(properties, &key)?;
        define_property(target, &key, &descriptor)?;
    }
    Ok(())
}

/// `SameValue`: like `===`, except `NaN` equals itself and `+0` differs
/// from `-0`.
pub(crate) fn same_value(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => {
            (a.is_nan() && b.is_nan()) || (a == b && a.is_sign_negative() == b.is_sign_negative())
        }
        _ => super::conversions::strict_equals(left, right),
    }
}

fn prototype_value(prototype: Option<Object>) -> Value {
    match prototype {
        Some(prototype) => Value::Object(prototype),
        None => Value::Null,
    }
}

fn integrity(value: &Value, freeze: bool) {
    let Some(object) = table(value) else {
        return;
    };
    for key in object.keys() {
        object.set_configurable(&key, false);
        if freeze && object.own_script_accessor(&key).is_none() {
            object.set_writable(&key, false);
        }
    }
    object.prevent_extensions();
}

fn test_integrity(value: &Value, frozen: bool) -> bool {
    let Some(object) = table(value) else {
        return true;
    };
    !object.is_extensible()
        && object.keys().iter().all(|key| {
            !object.is_configurable(key)
                && (!frozen
                    || object.is_read_only(key)
                    || object.own_script_accessor(key).is_some())
        })
}

/// The shared `Object` constructor with its static methods.
pub(crate) fn object_constructor() -> Function {
    static CONSTRUCTOR: OnceLock<Function> = OnceLock::new();
    CONSTRUCTOR.get_or_init(build_object_constructor).clone()
}

fn build_object_constructor() -> Function {
    let create: HostFunction = Arc::new(|args| {
        Ok(match args.first() {
            Some(value @ (Value::Object(_) | Value::Array(_) | Value::Function(_))) => {
                value.clone()
            }
            _ => Value::Object(Object::new()),
        })
    });
    let constructor = Function::from_host_constructor("Object", create.clone(), create);
    constructor.set_own("length", Value::Number(1.0));
    constructor.set_own("prototype", Value::Object(object_prototype()));
    object_prototype().set("constructor", Value::Function(constructor.clone()));
    object_prototype().set_enumerable("constructor", false);
    let statics = |name: &str, length: usize, body: HostFunction| {
        let method = Function::from_host(name, body);
        method.set_own("length", Value::Number(length as f64));
        constructor.set_own(name, Value::Function(method));
    };
    statics(
        "keys",
        1,
        Arc::new(|args| {
            let target = argument(args, 0);
            Ok(array_from_values(
                own_keys(&target, true)
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            ))
        }),
    );
    statics(
        "values",
        1,
        Arc::new(|args| {
            let target = argument(args, 0);
            let mut values = Vec::new();
            for key in own_keys(&target, true) {
                values.push(get_value_property(&target, &key)?);
            }
            Ok(array_from_values(values))
        }),
    );
    statics(
        "entries",
        1,
        Arc::new(|args| {
            let target = argument(args, 0);
            let mut entries = Vec::new();
            for key in own_keys(&target, true) {
                let value = get_value_property(&target, &key)?;
                entries.push(array_from_values(vec![Value::String(key), value]));
            }
            Ok(array_from_values(entries))
        }),
    );
    statics(
        "fromEntries",
        1,
        Arc::new(|args| {
            let object = Object::new();
            for entry in iterable_values(&argument(args, 0))? {
                let key = get_value_property(&entry, "0")?;
                let value = get_value_property(&entry, "1")?;
                object.set(to_property_key(&key), value);
            }
            Ok(Value::Object(object))
        }),
    );
    statics(
        "assign",
        2,
        Arc::new(|args| {
            let target = argument(args, 0);
            if matches!(target, Value::Undefined | Value::Null) {
                return Err(type_error("Cannot convert undefined or null to object"));
            }
            for source in args.iter().skip(1) {
                for key in own_keys(source, true) {
                    let value = get_value_property(source, &key)?;
                    set_value_property(&target, key, value)?;
                }
            }
            Ok(target)
        }),
    );
    statics(
        "create",
        2,
        Arc::new(|args| {
            let object = match argument(args, 0) {
                Value::Null => Object::with_null_prototype(),
                Value::Object(prototype) | Value::Array(prototype) => {
                    Object::with_prototype(Some(prototype))
                }
                Value::Function(_) => {
                    Object::with_prototype(Some(super::intrinsics::function_prototype()))
                }
                _ => return Err(type_error("Object prototype may only be an Object or null")),
            };
            let result = Value::Object(object);
            if let Some(properties) = args.get(1)
                && *properties != Value::Undefined
            {
                define_properties(&result, properties)?;
            }
            Ok(result)
        }),
    );
    statics(
        "defineProperty",
        3,
        Arc::new(|args| {
            let target = argument(args, 0);
            let key = to_property_key(&argument(args, 1));
            define_property(&target, &key, &argument(args, 2))?;
            Ok(target)
        }),
    );
    statics(
        "defineProperties",
        2,
        Arc::new(|args| {
            let target = argument(args, 0);
            require_object(&target, "Object.defineProperties")?;
            define_properties(&target, &argument(args, 1))?;
            Ok(target)
        }),
    );
    statics(
        "getOwnPropertyDescriptor",
        2,
        Arc::new(|args| {
            own_property_descriptor(&argument(args, 0), &to_property_key(&argument(args, 1)))
        }),
    );
    statics(
        "getOwnPropertyDescriptors",
        1,
        Arc::new(|args| {
            let target = argument(args, 0);
            let result = Object::new();
            for key in own_keys(&target, false) {
                result.set(key.clone(), own_property_descriptor(&target, &key)?);
            }
            Ok(Value::Object(result))
        }),
    );
    statics(
        "getOwnPropertyNames",
        1,
        Arc::new(|args| {
            Ok(array_from_values(
                own_keys(&argument(args, 0), false)
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            ))
        }),
    );
    statics(
        "getOwnPropertySymbols",
        1,
        Arc::new(|_| Ok(array_from_values(Vec::new()))),
    );
    statics(
        "getPrototypeOf",
        1,
        Arc::new(|args| {
            let target = argument(args, 0);
            if matches!(target, Value::Undefined | Value::Null) {
                return Err(type_error("Cannot convert undefined or null to object"));
            }
            // A derived class constructor inherits from its parent class.
            if let Value::Function(function) = &target
                && let Some(parent) = function.parent()
            {
                return Ok(Value::Function(parent.clone()));
            }
            Ok(prototype_value(effective_prototype(&target)))
        }),
    );
    statics(
        "setPrototypeOf",
        2,
        Arc::new(|args| {
            let target = argument(args, 0);
            let prototype = match argument(args, 1) {
                Value::Null => None,
                Value::Object(prototype) | Value::Array(prototype) => Some(prototype),
                Value::Function(_) => return Ok(target),
                _ => return Err(type_error("Object prototype may only be an Object or null")),
            };
            if let Value::Object(object) | Value::Array(object) = &target
                && !object.set_prototype(prototype)
            {
                return Err(type_error("Cyclic __proto__ value"));
            }
            Ok(target)
        }),
    );
    statics(
        "is",
        2,
        Arc::new(|args| {
            Ok(Value::Boolean(same_value(
                &argument(args, 0),
                &argument(args, 1),
            )))
        }),
    );
    for (name, freeze) in [("freeze", true), ("seal", false)] {
        statics(
            name,
            1,
            Arc::new(move |args| {
                let target = argument(args, 0);
                integrity(&target, freeze);
                Ok(target)
            }),
        );
    }
    for (name, frozen) in [("isFrozen", true), ("isSealed", false)] {
        statics(
            name,
            1,
            Arc::new(move |args| Ok(Value::Boolean(test_integrity(&argument(args, 0), frozen)))),
        );
    }
    statics(
        "preventExtensions",
        1,
        Arc::new(|args| {
            let target = argument(args, 0);
            if let Some(object) = table(&target) {
                object.prevent_extensions();
            }
            Ok(target)
        }),
    );
    statics(
        "isExtensible",
        1,
        Arc::new(|args| {
            Ok(Value::Boolean(
                table(&argument(args, 0)).is_some_and(|object| object.is_extensible()),
            ))
        }),
    );
    constructor
}

/// `Object.prototype.toString`'s `[object Tag]` for `value`.
pub(crate) fn to_string_tag(value: &Value) -> String {
    let tag = match value {
        Value::Undefined => "Undefined".to_owned(),
        Value::Null => "Null".to_owned(),
        Value::Array(_) => "Array".to_owned(),
        Value::Function(_) => "Function".to_owned(),
        Value::String(_) => "String".to_owned(),
        Value::Number(_) => "Number".to_owned(),
        Value::Boolean(_) => "Boolean".to_owned(),
        Value::Object(object) => {
            if object.regexp_data().is_some() {
                "RegExp".to_owned()
            } else {
                match object.get_property("@@toStringTag") {
                    Ok(Some(Value::String(tag))) => tag,
                    _ => "Object".to_owned(),
                }
            }
        }
    };
    format!("[object {tag}]")
}

/// Installs `Object.prototype`'s methods on `prototype`.
pub(super) fn install_prototype(prototype: &Object) {
    let method = |name: &str, length: usize, body: HostFunction| {
        let function = Function::from_host(name, body);
        function.set_own("length", Value::Number(length as f64));
        prototype.set(name, Value::Function(function));
        prototype.set_enumerable(name, false);
    };
    method(
        "hasOwnProperty",
        1,
        Arc::new(|args| {
            let key = to_property_key(&argument(args, 0));
            Ok(Value::Boolean(has_own_property(&host_this(), &key)))
        }),
    );
    method(
        "isPrototypeOf",
        1,
        Arc::new(|args| {
            let Some(this) = table(&host_this()) else {
                return Ok(Value::Boolean(false));
            };
            let target = argument(args, 0);
            if !matches!(
                target,
                Value::Object(_) | Value::Array(_) | Value::Function(_)
            ) {
                return Ok(Value::Boolean(false));
            }
            let mut current = effective_prototype(&target);
            while let Some(prototype) = current {
                if prototype == this {
                    return Ok(Value::Boolean(true));
                }
                current = effective_prototype(&Value::Object(prototype));
            }
            Ok(Value::Boolean(false))
        }),
    );
    method(
        "propertyIsEnumerable",
        1,
        Arc::new(|args| {
            let this = host_this();
            let key = to_property_key(&argument(args, 0));
            if !has_own_property(&this, &key) {
                return Ok(Value::Boolean(false));
            }
            Ok(Value::Boolean(own_keys(&this, true).contains(&key)))
        }),
    );
    method(
        "toString",
        0,
        Arc::new(|_| Ok(Value::String(to_string_tag(&host_this())))),
    );
    method(
        "toLocaleString",
        0,
        Arc::new(|_| {
            let this = host_this();
            let to_string = get_value_property(&this, "toString")?;
            match to_string {
                Value::Function(function) => call_function(&function, this, &[]),
                _ => Ok(Value::String(to_string_tag(&this))),
            }
        }),
    );
    method("valueOf", 0, Arc::new(|_| Ok(host_this())));
}
