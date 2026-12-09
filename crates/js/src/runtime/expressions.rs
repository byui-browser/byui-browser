//! Semantics of the expression forms beyond plain operators, shared by the
//! tree-walk evaluator and the bytecode VM: `in`, `instanceof`, `delete`,
//! spread, and the nullish test behind `??` and `?.`.

use super::array::array_len;
use super::non_object;
use crate::{JsError, JsErrorCategory, JsResult, Object, Value};

/// Whether `value` is `null` or `undefined`, the values `??`, `?.`, and `??=`
/// treat as missing.
pub(crate) fn is_nullish(value: &Value) -> bool {
    matches!(value, Value::Undefined | Value::Null)
}

/// `key in target`: whether `target` has the property, own or inherited.
///
/// Objects, arrays, and functions follow their prototype chains, ending at
/// the intrinsic prototype for their kind. Any other right operand is a
/// runtime error.
pub(crate) fn has_property(target: &Value, key: &str) -> JsResult<bool> {
    match target {
        Value::Object(_) | Value::Array(_) | Value::Function(_) => {
            if super::object_builtins::has_own_property(target, key) {
                return Ok(true);
            }
            // A derived class constructor inherits its parent's statics.
            if let Value::Function(function) = target
                && let Some(parent) = function.parent()
            {
                return has_property(&Value::Function(parent.clone()), key);
            }
            let mut current = super::intrinsics::effective_prototype(target);
            while let Some(object) = current {
                if object.contains_key(key) || object.get_own(key).is_some() {
                    return Ok(true);
                }
                current = super::intrinsics::effective_prototype(&Value::Object(object));
            }
            Ok(false)
        }
        // Primitives throw in JavaScript; property *reads* still consult
        // String.prototype / Number.prototype, but `in` does not.
        other => Err(JsError::with_context(
            JsErrorCategory::Runtime,
            format!("Cannot use 'in' operator to search for `{key}` in `{other}`"),
            "in operator",
        )),
    }
}

/// `value instanceof constructor`: whether the constructor's `prototype`
/// object is on the prototype chain of `value`.
///
/// The chain includes the intrinsic prototype of the value's kind, so
/// `[] instanceof Array`, `f instanceof Function`, and `{} instanceof Object`
/// hold. Bound functions test against their target. The right operand must
/// be a function with an object-valued `prototype`; anything else is a
/// runtime error. Primitives are never instances.
pub(crate) fn instance_of(value: &Value, constructor: &Value) -> JsResult<bool> {
    let Value::Function(constructor) = constructor else {
        return Err(JsError::with_context(
            JsErrorCategory::Runtime,
            "Right-hand side of 'instanceof' is not callable",
            "instanceof operator",
        ));
    };
    let mut constructor = constructor.clone();
    while let Some(bound) = constructor.bound_parts() {
        constructor = bound.target.clone();
    }
    let Some(Value::Object(prototype) | Value::Array(prototype)) = constructor.get_own("prototype")
    else {
        return Err(JsError::with_context(
            JsErrorCategory::Runtime,
            "Function has a non-object prototype in 'instanceof' check",
            "instanceof operator",
        ));
    };
    if !matches!(
        value,
        Value::Object(_) | Value::Array(_) | Value::Function(_)
    ) {
        return Ok(false);
    }
    let mut current = super::intrinsics::effective_prototype(value);
    while let Some(candidate) = current {
        if candidate == prototype {
            return Ok(true);
        }
        current = super::intrinsics::effective_prototype(&Value::Object(candidate));
    }
    Ok(false)
}

/// `delete target[key]`, returning the boolean the expression evaluates to.
///
/// Own properties of objects and arrays are removed; deleting an array
/// element leaves a hole that reads as `undefined`. Properties that cannot be
/// deleted (`length`, read-only and host accessor properties) report `false`
/// and stay. Primitives other than `null` and `undefined` report `true`
/// without effect, except a string's `length` and indices. `null` and
/// `undefined` are runtime errors, and so is a function, because functions do
/// not support property removal.
pub(crate) fn delete_property(target: &Value, key: &str) -> JsResult<bool> {
    match target {
        Value::Object(object) => object.delete_own(key),
        Value::Array(array) => Ok(key != "length" && array.delete_own(key)?),
        Value::String(text) => {
            let is_index = key
                .parse::<usize>()
                .is_ok_and(|index| index < text.chars().count());
            Ok(key != "length" && !is_index)
        }
        Value::Boolean(_) | Value::Number(_) => Ok(true),
        Value::Function(_) => Err(JsError::with_context(
            JsErrorCategory::Runtime,
            format!("Cannot delete property `{key}` of a function"),
            "delete expression",
        )),
        Value::Undefined | Value::Null => {
            Err(non_object(target, "delete", key, "delete expression"))
        }
    }
}

/// The values `...value` contributes in an array literal or argument list.
///
/// Arrays contribute their elements in order, with holes as `undefined`, and
/// strings their characters. An object with a `Symbol.iterator` method (such
/// as the result of `matchAll`) contributes each value its iterator yields,
/// up to [`super::MAX_ARRAY_LENGTH`]. Every other value is a runtime error.
pub(crate) fn spread_values(value: &Value) -> JsResult<Vec<Value>> {
    match value {
        Value::Array(array) => Ok((0..array_len(array))
            .map(|index| {
                array
                    .get_own(&index.to_string())
                    .unwrap_or(Value::Undefined)
            })
            .collect()),
        Value::String(text) => Ok(text
            .chars()
            .map(|character| Value::String(character.to_string()))
            .collect()),
        Value::Object(object) if object.get_property("@@iterator")?.is_some() => {
            iterate(value, object)
        }
        other => Err(JsError::with_context(
            JsErrorCategory::Runtime,
            format!("`{other}` is not iterable"),
            "spread",
        )),
    }
}

/// `{ ...source }`: copies the own enumerable properties of `source` onto
/// `target`, in order.
///
/// `null` and `undefined` contribute nothing, an array contributes its
/// elements under their indices (not `length`), a string its characters, and
/// functions and other primitives nothing. A failing host getter on an
/// object source is returned as the error.
pub(crate) fn copy_data_properties(target: &Object, source: &Value) -> JsResult<()> {
    match source {
        Value::Object(object) => {
            for key in object.enumerable_keys() {
                if let Some(value) = object.get_property(&key)? {
                    target.set(key, value);
                }
            }
        }
        Value::Array(array) => {
            for key in array.enumerable_keys() {
                if key != "length"
                    && let Some(value) = array.get_own(&key)
                {
                    target.set(key, value);
                }
            }
        }
        Value::String(text) => {
            for (index, character) in text.chars().enumerate() {
                target.set(index.to_string(), Value::String(character.to_string()));
            }
        }
        Value::Undefined
        | Value::Null
        | Value::Boolean(_)
        | Value::Number(_)
        | Value::Function(_) => {}
    }
    Ok(())
}

/// Collects every value from `value[Symbol.iterator]()`.
fn iterate(value: &Value, object: &Object) -> JsResult<Vec<Value>> {
    let not_iterable = |message: &str| {
        JsError::with_context(JsErrorCategory::Runtime, message.to_owned(), "spread")
    };
    let Some(Value::Function(method)) = object.get_property("@@iterator")? else {
        return Err(not_iterable("Symbol.iterator is not a function"));
    };
    let Value::Object(iterator) = method.call_with_this(value.clone(), &[])? else {
        return Err(not_iterable("iterator method did not return an object"));
    };
    let Some(Value::Function(next)) = iterator.get_property("next")? else {
        return Err(not_iterable("iterator has no next method"));
    };
    let mut values = Vec::new();
    loop {
        let Value::Object(result) = next.call_with_this(Value::Object(iterator.clone()), &[])?
        else {
            return Err(not_iterable("iterator result is not an object"));
        };
        let done = result.get_property("done")?.unwrap_or(Value::Undefined);
        if super::conversions::is_truthy(&done) {
            return Ok(values);
        }
        if values.len() >= super::MAX_ARRAY_LENGTH {
            return Err(JsError::with_context(
                JsErrorCategory::Limit,
                "Spread produced too many values",
                "spread",
            ));
        }
        values.push(result.get_property("value")?.unwrap_or(Value::Undefined));
    }
}
