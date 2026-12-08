//! `Proxy` (basic `get`, `set`, `deleteProperty`, and `ownKeys` traps over
//! object targets) and a minimal `BigInt`.
//!
//! Proxy limitations: the proxy is an ordinary object whose property hooks
//! forward to the handler, so traps run only for property reads, writes,
//! deletes, and key listing. The `has` trap is not consulted (`in` checks
//! the `ownKeys` result instead), and there are no `apply`, `construct`,
//! `defineProperty`, or prototype traps; function targets are not
//! callable through the proxy. `Proxy.revocable` is not provided.
//!
//! BigInt limitation: the engine has no bigint primitive. `BigInt(n)`
//! returns the integral Number value of `n` (throwing `RangeError` for
//! non-integers), so `typeof BigInt(0)` is `"number"` and feature checks
//! for real bigints fail. `BigInt.asIntN` / `asUintN` wrap within 64 bits.

use std::sync::{Arc, OnceLock};

use super::array_methods::elements;
use super::conversions::{is_truthy, to_js_string, to_number};
use super::intrinsics::{
    call_function, get_value_property, range_error, set_value_property, type_error,
};
use super::{Function, Object};
use crate::{JsResult, Value};

fn trap(handler: &Value, name: &str) -> JsResult<Option<Function>> {
    match get_value_property(handler, name)? {
        Value::Function(function) => Ok(Some(function)),
        Value::Undefined | Value::Null => Ok(None),
        _ => Err(type_error(&format!("proxy trap {name} is not a function"))),
    }
}

fn create_proxy(args: &[Value]) -> JsResult<Value> {
    let target = args.first().cloned().unwrap_or(Value::Undefined);
    let handler = args.get(1).cloned().unwrap_or(Value::Undefined);
    if !matches!(
        target,
        Value::Object(_) | Value::Array(_) | Value::Function(_)
    ) || !matches!(handler, Value::Object(_))
    {
        return Err(type_error(
            "Cannot create proxy with a non-object as target or handler",
        ));
    }
    let proxy = Object::new();
    let weak = proxy.downgrade();
    let receiver = move || {
        weak.upgrade()
            .map(Value::Object)
            .unwrap_or(Value::Undefined)
    };
    let get = {
        let (target, handler, receiver) = (target.clone(), handler.clone(), receiver.clone());
        Arc::new(move |key: &str| -> JsResult<Option<Value>> {
            let value = match trap(&handler, "get")? {
                Some(get) => call_function(
                    &get,
                    handler.clone(),
                    &[target.clone(), Value::String(key.to_owned()), receiver()],
                )?,
                None => get_value_property(&target, key)?,
            };
            Ok(Some(value))
        })
    };
    let set = {
        let (target, handler) = (target.clone(), handler.clone());
        Arc::new(move |key: &str, value: Value| -> JsResult<bool> {
            match trap(&handler, "set")? {
                Some(set) => {
                    call_function(
                        &set,
                        handler.clone(),
                        &[
                            target.clone(),
                            Value::String(key.to_owned()),
                            value,
                            receiver(),
                        ],
                    )?;
                }
                None => set_value_property(&target, key.to_owned(), value)?,
            }
            Ok(true)
        })
    };
    let keys = {
        let (target, handler) = (target.clone(), handler.clone());
        Arc::new(move || -> JsResult<Vec<String>> {
            if let Some(own_keys) = trap(&handler, "ownKeys")? {
                let list =
                    call_function(&own_keys, handler.clone(), std::slice::from_ref(&target))?;
                return Ok(elements(&list)?.iter().map(to_js_string).collect());
            }
            Ok(match &target {
                Value::Object(object) | Value::Array(object) => object.keys(),
                _ => Vec::new(),
            })
        })
    };
    proxy.set_property_hooks(get, set, keys);
    let deleter = {
        let (target, handler) = (target.clone(), handler.clone());
        Arc::new(move |key: &str| -> JsResult<Option<bool>> {
            match trap(&handler, "deleteProperty")? {
                Some(delete) => {
                    let result = call_function(
                        &delete,
                        handler.clone(),
                        &[target.clone(), Value::String(key.to_owned())],
                    )?;
                    Ok(Some(is_truthy(&result)))
                }
                None => Ok(Some(super::delete_property(&target, key)?)),
            }
        })
    };
    proxy.set_property_deleter(deleter);
    Ok(Value::Object(proxy))
}

/// The shared `Proxy` constructor.
pub(crate) fn proxy_constructor() -> Function {
    static CONSTRUCTOR: OnceLock<Function> = OnceLock::new();
    CONSTRUCTOR
        .get_or_init(|| {
            let constructor = Function::from_host_constructor(
                "Proxy",
                Arc::new(|_| Err(type_error("Constructor Proxy requires 'new'"))),
                Arc::new(create_proxy),
            );
            constructor.set_own("length", Value::Number(2.0));
            constructor
        })
        .clone()
}

fn integral(value: &Value) -> JsResult<f64> {
    let number = match value {
        Value::String(text) => {
            let text = text.trim();
            if text.is_empty() {
                0.0
            } else {
                to_number(&Value::String(text.to_owned()))
            }
        }
        other => to_number(other),
    };
    if !number.is_finite() || number.fract() != 0.0 {
        return Err(range_error(&format!(
            "The number {} cannot be converted to a BigInt because it is not an integer",
            to_js_string(value)
        )));
    }
    Ok(number)
}

/// The shared `BigInt` function with `asIntN` and `asUintN`.
pub(crate) fn bigint_function() -> Function {
    static FUNCTION: OnceLock<Function> = OnceLock::new();
    FUNCTION
        .get_or_init(|| {
            let function = Function::from_host_constructor(
                "BigInt",
                Arc::new(|args| {
                    Ok(Value::Number(integral(
                        args.first().unwrap_or(&Value::Undefined),
                    )?))
                }),
                Arc::new(|_| Err(type_error("BigInt is not a constructor"))),
            );
            for (name, signed) in [("asIntN", true), ("asUintN", false)] {
                let method = Function::from_host(
                    name,
                    Arc::new(move |args| {
                        let bits = to_number(args.first().unwrap_or(&Value::Undefined))
                            .clamp(0.0, 64.0) as u32;
                        let value = integral(args.get(1).unwrap_or(&Value::Undefined))?;
                        if bits == 0 {
                            return Ok(Value::Number(0.0));
                        }
                        let raw = value as i128 as u64;
                        let masked = if bits == 64 {
                            raw
                        } else {
                            raw & ((1u64 << bits) - 1)
                        };
                        let result = if signed && bits < 64 && masked >> (bits - 1) & 1 == 1 {
                            masked as i128 - (1i128 << bits)
                        } else if signed && bits == 64 {
                            masked as i64 as i128
                        } else {
                            masked as i128
                        };
                        Ok(Value::Number(result as f64))
                    }),
                );
                method.set_own("length", Value::Number(2.0));
                function.set_own(name, Value::Function(method));
            }
            function
        })
        .clone()
}
