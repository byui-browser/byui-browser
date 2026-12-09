//! Core constructors and namespaces exposed in every realm.

use std::sync::Arc;

use super::conversions::{to_int32, to_number};
use super::{Function, Object};
use crate::{JsError, Value};

/// Installs core ECMAScript values supported by this runtime.
pub(super) fn install(state: &super::GlobalState) {
    for name in ["Object", "Boolean"] {
        if let Some(value) = value(name) {
            state.install_host(name, value);
        }
    }
    state.install_host("NaN", Value::Number(f64::NAN));
    state.install_host("Infinity", Value::Number(f64::INFINITY));
    state.install_host("Math", Value::Object(math_namespace()));
    state.install_host("JSON", Value::Object(json_namespace()));
    state.install_host("Intl", Value::Object(super::intl::intl_namespace()));
}

/// Returns a fresh standard global for the standalone VM environment.
pub(crate) fn value(name: &str) -> Option<Value> {
    match name {
        "Object" => Some(Value::Function(object_constructor())),
        "Boolean" => Some(Value::Function(boolean_constructor())),
        "Math" => Some(Value::Object(math_namespace())),
        "JSON" => Some(Value::Object(json_namespace())),
        "Intl" => Some(Value::Object(super::intl::intl_namespace())),
        "NaN" => Some(Value::Number(f64::NAN)),
        "Infinity" => Some(Value::Number(f64::INFINITY)),
        _ => None,
    }
}

fn object_constructor() -> Function {
    super::object_builtins::object_constructor()
}

/// Installs `Boolean.prototype.toString` and `valueOf` on `prototype`.
pub(super) fn install_boolean_prototype(prototype: &Object) {
    fn this_boolean() -> crate::JsResult<bool> {
        match super::host_this() {
            Value::Boolean(value) => Ok(value),
            Value::Object(object) => match object.get_own("[[BooleanData]]") {
                Some(Value::Boolean(value)) => Ok(value),
                _ => Err(super::intrinsics::type_error(
                    "Boolean.prototype method called on incompatible receiver",
                )),
            },
            _ => Err(super::intrinsics::type_error(
                "Boolean.prototype method called on incompatible receiver",
            )),
        }
    }
    prototype.set_method(
        "toString",
        Arc::new(|_| Ok(Value::String(this_boolean()?.to_string()))),
    );
    prototype.set_method("valueOf", Arc::new(|_| Ok(Value::Boolean(this_boolean()?))));
    prototype.set_enumerable("toString", false);
    prototype.set_enumerable("valueOf", false);
}

fn boolean_constructor() -> Function {
    let convert = |args: &[Value]| Value::Boolean(args.first().is_some_and(truthy));
    let function = Function::from_host_constructor(
        "Boolean",
        Arc::new(move |args| Ok(convert(args))),
        Arc::new(move |args| Ok(Value::Object(boolean_box(args.first())))),
    );
    let prototype = super::intrinsics::boolean_prototype();
    function.set_own("prototype", Value::Object(prototype.clone()));
    prototype.set("constructor", Value::Function(function.clone()));
    prototype.set_enumerable("constructor", false);
    function
}

fn boolean_box(value: Option<&Value>) -> Object {
    let object = Object::with_prototype(Some(super::intrinsics::boolean_prototype()));
    object.set_read_only("[[BooleanData]]", Value::Boolean(value.is_some_and(truthy)));
    object.set_enumerable("[[BooleanData]]", false);
    object
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Undefined | Value::Null => false,
        Value::Boolean(v) => *v,
        Value::Number(v) => *v != 0.0 && !v.is_nan(),
        Value::String(v) => !v.is_empty(),
        _ => true,
    }
}

/// `Math.round`: rounds half-way cases toward +Infinity and keeps `-0`.
fn js_round(value: f64) -> f64 {
    if !value.is_finite() || value.fract() == 0.0 {
        return value;
    }
    let floor = value.floor();
    let rounded = if value - floor >= 0.5 {
        floor + 1.0
    } else {
        floor
    };
    if rounded == 0.0 && value < 0.0 {
        -0.0
    } else {
        rounded
    }
}

/// `Math.clz32`: leading zero bits of the argument's `ToUint32` value.
fn clz32(value: f64) -> f64 {
    f64::from(
        to_int32(&Value::Number(value))
            .cast_unsigned()
            .leading_zeros(),
    )
}

fn math_namespace() -> Object {
    let math = Object::new();
    for (name, value) in [
        ("PI", std::f64::consts::PI),
        ("E", std::f64::consts::E),
        ("LN2", std::f64::consts::LN_2),
        ("LN10", std::f64::consts::LN_10),
        ("SQRT2", std::f64::consts::SQRT_2),
        ("LOG2E", std::f64::consts::LOG2_E),
        ("LOG10E", std::f64::consts::LOG10_E),
    ] {
        math.set_read_only(name, Value::Number(value));
    }
    for (name, operation) in [
        ("abs", f64::abs as fn(f64) -> f64),
        ("floor", f64::floor),
        ("ceil", f64::ceil),
        ("round", js_round),
        ("clz32", clz32),
        ("asin", f64::asin),
        ("atan", f64::atan),
        ("log2", f64::log2),
        ("trunc", f64::trunc),
        ("sqrt", f64::sqrt),
        ("sin", f64::sin),
        ("cos", f64::cos),
        ("tan", f64::tan),
        ("log", f64::ln),
        ("exp", f64::exp),
        ("acos", f64::acos),
        ("acosh", f64::acosh),
        ("asinh", f64::asinh),
        ("atanh", f64::atanh),
        ("cbrt", f64::cbrt),
        ("cosh", f64::cosh),
        ("sinh", f64::sinh),
        ("tanh", f64::tanh),
        ("expm1", f64::exp_m1),
        ("log1p", f64::ln_1p),
        ("log10", f64::log10),
    ] {
        math.set_method(
            name,
            Arc::new(move |args| {
                Ok(Value::Number(operation(
                    args.first().map(to_number).unwrap_or(f64::NAN),
                )))
            }),
        );
    }
    math.set_method(
        "atan2",
        Arc::new(|args| {
            Ok(Value::Number(
                to_number(args.first().unwrap_or(&Value::Undefined))
                    .atan2(to_number(args.get(1).unwrap_or(&Value::Undefined))),
            ))
        }),
    );
    // Keep the requested misspelling available alongside the standard name.
    math.set_method(
        "atam2",
        Arc::new(|args| {
            Ok(Value::Number(
                to_number(args.first().unwrap_or(&Value::Undefined))
                    .atan2(to_number(args.get(1).unwrap_or(&Value::Undefined))),
            ))
        }),
    );
    math.set_method(
        "hypot",
        Arc::new(|args| {
            let mut result: f64 = 0.0;
            for arg in args {
                let value = to_number(arg);
                if value.is_infinite() {
                    return Ok(Value::Number(f64::INFINITY));
                }
                if value.is_nan() {
                    return Ok(Value::Number(f64::NAN));
                }
                result = result.hypot(value);
            }
            Ok(Value::Number(result))
        }),
    );
    math.set_method(
        "fround",
        Arc::new(|args| {
            Ok(Value::Number(
                (args.first().map(to_number).unwrap_or(f64::NAN) as f32) as f64,
            ))
        }),
    );
    math.set_method(
        "imul",
        Arc::new(|args| {
            let left = to_int32(args.first().unwrap_or(&Value::Undefined));
            let right = to_int32(args.get(1).unwrap_or(&Value::Undefined));
            Ok(Value::Number(f64::from(left.wrapping_mul(right))))
        }),
    );
    math.set_method(
        "random",
        Arc::new(|_| {
            let mut bytes = [0_u8; 8];
            getrandom::fill(&mut bytes)
                .map_err(|error| JsError::runtime(format!("Math.random failed: {error}")))?;
            let bits = u64::from_ne_bytes(bytes) >> 11;
            Ok(Value::Number(bits as f64 / ((1_u64 << 53) as f64)))
        }),
    );
    math.set_method(
        "sign",
        Arc::new(|args| {
            let value = args.first().map(to_number).unwrap_or(f64::NAN);
            Ok(Value::Number(if value.is_nan() || value == 0.0 {
                value
            } else if value.is_sign_positive() {
                1.0
            } else {
                -1.0
            }))
        }),
    );
    for (name, operation) in [("max", f64::max as fn(f64, f64) -> f64), ("min", f64::min)] {
        math.set_method(
            name,
            Arc::new(move |args| {
                if args.is_empty() {
                    return Ok(Value::Number(if name == "max" {
                        f64::NEG_INFINITY
                    } else {
                        f64::INFINITY
                    }));
                }
                let mut result = if name == "max" {
                    f64::NEG_INFINITY
                } else {
                    f64::INFINITY
                };
                for arg in args {
                    let value = to_number(arg);
                    if value.is_nan() {
                        return Ok(Value::Number(f64::NAN));
                    }
                    result = operation(result, value);
                }
                Ok(Value::Number(result))
            }),
        );
    }
    math.set_method(
        "pow",
        Arc::new(|args| {
            Ok(Value::Number(
                to_number(args.first().unwrap_or(&Value::Undefined))
                    .powf(to_number(args.get(1).unwrap_or(&Value::Undefined))),
            ))
        }),
    );
    math
}

fn json_namespace() -> Object {
    super::json::json_namespace()
}
