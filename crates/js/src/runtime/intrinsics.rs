//! Intrinsic prototypes shared by every value of a kind, the realm context
//! native built-ins run in, and property access on any value.
//!
//! Plain objects, arrays, functions, and primitives do not store a link to
//! their built-in prototype. Instead, a property read that misses every own
//! property and explicit prototype falls back to the intrinsic for the
//! value's kind: [`object_prototype`] for objects (unless created with a
//! `null` prototype), [`array_prototype`] for arrays, [`function_prototype`]
//! for functions, and the `String`/`Number`/`Boolean` prototypes for
//! primitives. Scripts can read and patch these objects through
//! `Array.prototype` and friends, and the patches are seen by every value.
//!
//! Limitation: intrinsics are process-wide, like the existing
//! `String.prototype` and `Error.prototype`, so a script that patches a
//! built-in prototype affects every realm in the process.
//!
//! Native built-ins that call back into script (`Array.prototype.map`,
//! promise reactions, getters) run bytecode callbacks in a nested VM. The VM
//! records the realm globals it is executing with in a thread-local slot
//! ([`with_globals`]), so those nested calls still resolve global names.

use std::cell::RefCell;
use std::sync::OnceLock;

use super::{Function, GlobalState, Object, non_object};
use crate::{JsError, JsResult, Value};

thread_local! {
    static CURRENT_GLOBALS: RefCell<Option<GlobalState>> = const { RefCell::new(None) };
}

/// The realm globals of the innermost running evaluation on this thread.
pub(crate) fn current_globals() -> Option<GlobalState> {
    CURRENT_GLOBALS.with(|slot| slot.borrow().clone())
}

/// Runs `body` with `globals` as the current realm, restoring the previous
/// one afterwards. `None` keeps whatever realm is already current.
pub(crate) fn with_globals<T>(globals: Option<GlobalState>, body: impl FnOnce() -> T) -> T {
    let Some(globals) = globals else {
        return body();
    };
    let previous = CURRENT_GLOBALS.with(|slot| slot.borrow_mut().replace(globals));
    let result = body();
    CURRENT_GLOBALS.with(|slot| *slot.borrow_mut() = previous);
    result
}

/// Calls `function` with `this` and `arguments` from native code.
///
/// Host functions run directly; bytecode functions run in a nested VM that
/// keeps the current realm's globals; tree-walk functions use the
/// interpreter.
pub(crate) fn call_function(
    function: &Function,
    this: Value,
    arguments: &[Value],
) -> JsResult<Value> {
    if function.template().is_some() {
        return crate::Vm::call_function(function.clone(), this, arguments);
    }
    if let Some(result) = function.call_host(&this, arguments) {
        return result;
    }
    function.call_with_this(this, arguments)
}

/// A thrown `TypeError` carrying `message`.
pub(crate) fn type_error(message: &str) -> JsError {
    JsError::thrown(super::errors::new_error("TypeError", message))
}

/// A thrown `RangeError` carrying `message`.
pub(crate) fn range_error(message: &str) -> JsError {
    JsError::thrown(super::errors::new_error("RangeError", message))
}

/// The shared `Object.prototype`. Its own prototype is `null`.
pub(crate) fn object_prototype() -> Object {
    static PROTOTYPE: OnceLock<Object> = OnceLock::new();
    PROTOTYPE
        .get_or_init(|| {
            let prototype = Object::with_null_prototype();
            super::object_builtins::install_prototype(&prototype);
            prototype
        })
        .clone()
}

/// The shared `Function.prototype`, inheriting from `Object.prototype`.
pub(crate) fn function_prototype() -> Object {
    static PROTOTYPE: OnceLock<Object> = OnceLock::new();
    PROTOTYPE
        .get_or_init(|| {
            let prototype = Object::with_prototype(Some(object_prototype()));
            super::function_builtins::install_prototype(&prototype);
            prototype
        })
        .clone()
}

/// The shared `Array.prototype`, inheriting from `Object.prototype`.
pub(crate) fn array_prototype() -> Object {
    static PROTOTYPE: OnceLock<Object> = OnceLock::new();
    PROTOTYPE
        .get_or_init(|| {
            let prototype = Object::with_prototype(Some(object_prototype()));
            super::array_methods::install_prototype(&prototype);
            prototype
        })
        .clone()
}

/// The shared `Boolean.prototype`, inheriting from `Object.prototype`.
pub(crate) fn boolean_prototype() -> Object {
    static PROTOTYPE: OnceLock<Object> = OnceLock::new();
    PROTOTYPE
        .get_or_init(|| {
            let prototype = Object::with_prototype(Some(object_prototype()));
            super::core::install_boolean_prototype(&prototype);
            prototype
        })
        .clone()
}

/// The prototype `value` inherits from, as `Object.getPrototypeOf` reports
/// it: an explicit link when one was set, otherwise the intrinsic for the
/// value's kind. `None` for `null`-prototype objects, `Object.prototype`,
/// `null`, and `undefined`.
pub(crate) fn effective_prototype(value: &Value) -> Option<Object> {
    match value {
        Value::Object(object) => {
            if let Some(prototype) = object.prototype() {
                return Some(prototype);
            }
            let fallback = object_prototype();
            (!object.has_null_prototype() && *object != fallback).then_some(fallback)
        }
        Value::Array(array) => array
            .prototype()
            .or_else(|| (!array.has_null_prototype()).then(array_prototype)),
        Value::Function(_) => Some(function_prototype()),
        Value::String(_) => Some(super::primitives::string_prototype()),
        Value::Number(_) => Some(super::primitives::number_prototype()),
        Value::Boolean(_) => Some(boolean_prototype()),
        Value::Undefined | Value::Null => None,
    }
}

/// Reads `target[key]` the way a script does, following explicit prototype
/// chains and then the intrinsic prototype for the value's kind. Getters run
/// with `target` as `this`. Reading from `null` or `undefined` is an error.
pub(crate) fn get_value_property(target: &Value, key: &str) -> JsResult<Value> {
    match target {
        Value::Object(object) => Ok(object
            .get_property_with_receiver(key, target)?
            .unwrap_or(Value::Undefined)),
        Value::Array(array) => super::array::get_array_property_checked(array, key, target),
        Value::String(text) => super::primitives::get_string_property(text, key),
        Value::Number(_) => super::primitives::get_number_property(key),
        Value::Boolean(_) => Ok(boolean_prototype()
            .get_property_with_receiver(key, target)?
            .unwrap_or(Value::Undefined)),
        Value::Function(function) => get_function_property(function, key, target),
        Value::Undefined | Value::Null => Err(non_object(target, "read", key, "property access")),
    }
}

/// Reads a property of a function: its own properties, then `name` and
/// `length`, then (for a derived class) its parent class constructor, then
/// `Function.prototype`. The parent step gives classes static inheritance:
/// `class B extends A {}` reads `B.create` from `A.create`.
fn get_function_property(function: &Function, key: &str, receiver: &Value) -> JsResult<Value> {
    if let Some(value) = function.get_own(key) {
        return Ok(value);
    }
    if let Some(getter) = function.script_getter(key) {
        return call_function(&getter, receiver.clone(), &[]);
    }
    match key {
        "name" => return Ok(Value::String(function.name().to_owned())),
        "length" => return Ok(Value::Number(function.declared_length() as f64)),
        _ => {}
    }
    if let Some(parent) = function.parent() {
        return get_function_property(parent, key, receiver);
    }
    Ok(function_prototype()
        .get_property_with_receiver(key, receiver)?
        .unwrap_or(Value::Undefined))
}

/// Writes `target[key] = value` the way a script does. Writing a property of
/// a primitive is an error, as in strict-mode JavaScript.
pub(crate) fn set_value_property(target: &Value, key: String, value: Value) -> JsResult<()> {
    match target {
        Value::Object(object) => object.set_property(key, value),
        Value::Array(array) => super::array::set_array_property(array, &key, value),
        Value::Function(function) => {
            if let Some(setter) = function.script_setter(&key) {
                call_function(&setter, target.clone(), &[value])?;
                return Ok(());
            }
            if function.set_own(&key, value) {
                Ok(())
            } else {
                Err(non_object(target, "set", &key, "property assignment"))
            }
        }
        Value::String(_)
        | Value::Number(_)
        | Value::Boolean(_)
        | Value::Undefined
        | Value::Null => Err(non_object(target, "set", &key, "property assignment")),
    }
}
