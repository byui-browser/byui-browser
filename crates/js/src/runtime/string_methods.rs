//! Further `String.prototype` / `String` and `Number.prototype` / `Number`
//! members, installed next to the core ones in `primitives`.
//!
//! Strings are stored as UTF-8 and indexed by Unicode scalar value, like
//! the rest of the runtime's string methods, so `charCodeAt` and
//! `codePointAt` agree for characters outside the Basic Multilingual Plane
//! (no surrogate halves are exposed). `localeCompare` compares by UTF-16
//! code units rather than by locale collation, and `normalize` returns the
//! string unchanged.

use std::sync::Arc;

use super::array_methods::{IteratorKind, array_from_values, array_iterator, to_integer};
use super::conversions::{number_to_string, to_js_string, to_number};
use super::intrinsics::range_error;
use super::{Function, Object, host_this};
use crate::{HostFunction, JsResult, Value};

fn this_text() -> String {
    match host_this() {
        Value::String(text) => text,
        other => to_js_string(&other),
    }
}

fn argument(args: &[Value], index: usize) -> Value {
    args.get(index).cloned().unwrap_or(Value::Undefined)
}

fn method(prototype: &Object, name: &str, length: usize, body: HostFunction) {
    let function = Function::from_host(name, body);
    function.set_own("length", Value::Number(length as f64));
    prototype.set(name, Value::Function(function));
    prototype.set_enumerable(name, false);
}

fn pad(args: &[Value], at_start: bool) -> JsResult<Value> {
    let text = this_text();
    let target = to_integer(&argument(args, 0)).max(0) as usize;
    let filler = match args.get(1) {
        None | Some(Value::Undefined) => " ".to_owned(),
        Some(value) => to_js_string(value),
    };
    let length = text.chars().count();
    if target <= length || filler.is_empty() {
        return Ok(Value::String(text));
    }
    if target > super::MAX_ARRAY_LENGTH * 16 {
        return Err(range_error("Invalid string length"));
    }
    let padding: String = filler.chars().cycle().take(target - length).collect();
    Ok(Value::String(if at_start {
        padding + &text
    } else {
        text + &padding
    }))
}

/// Installs the string methods not provided by `primitives`.
pub(super) fn install_string_methods(prototype: &Object) {
    method(
        prototype,
        "substr",
        2,
        Arc::new(|args| {
            let chars: Vec<char> = this_text().chars().collect();
            let length = chars.len() as i64;
            let mut start = to_integer(&argument(args, 0));
            if start < 0 {
                start = (length + start).max(0);
            }
            let start = start.min(length);
            let count = match args.get(1) {
                None | Some(Value::Undefined) => length - start,
                Some(value) => to_integer(value).clamp(0, length - start),
            };
            Ok(Value::String(
                chars[start as usize..(start + count) as usize]
                    .iter()
                    .collect(),
            ))
        }),
    );
    method(
        prototype,
        "codePointAt",
        1,
        Arc::new(|args| {
            let index = to_integer(&argument(args, 0));
            if index < 0 {
                return Ok(Value::Undefined);
            }
            Ok(this_text()
                .chars()
                .nth(index as usize)
                .map(|character| Value::Number(f64::from(character as u32)))
                .unwrap_or(Value::Undefined))
        }),
    );
    method(
        prototype,
        "at",
        1,
        Arc::new(|args| {
            let chars: Vec<char> = this_text().chars().collect();
            let length = chars.len() as i64;
            let index = to_integer(&argument(args, 0));
            let index = if index < 0 { length + index } else { index };
            if index < 0 || index >= length {
                return Ok(Value::Undefined);
            }
            Ok(Value::String(chars[index as usize].to_string()))
        }),
    );
    method(prototype, "padStart", 2, Arc::new(|args| pad(args, true)));
    method(prototype, "padEnd", 2, Arc::new(|args| pad(args, false)));
    let trim_start = |_: &[Value]| -> JsResult<Value> {
        Ok(Value::String(
            this_text()
                .trim_start_matches(crate::lexer::is_js_whitespace)
                .to_owned(),
        ))
    };
    let trim_end = |_: &[Value]| -> JsResult<Value> {
        Ok(Value::String(
            this_text()
                .trim_end_matches(crate::lexer::is_js_whitespace)
                .to_owned(),
        ))
    };
    method(prototype, "trimLeft", 0, Arc::new(trim_start));
    method(prototype, "trimRight", 0, Arc::new(trim_end));
    method(
        prototype,
        "localeCompare",
        1,
        Arc::new(|args| {
            let text = this_text();
            let other = to_js_string(&argument(args, 0));
            Ok(Value::Number(
                match text.encode_utf16().cmp(other.encode_utf16()) {
                    std::cmp::Ordering::Less => -1.0,
                    std::cmp::Ordering::Equal => 0.0,
                    std::cmp::Ordering::Greater => 1.0,
                },
            ))
        }),
    );
    method(
        prototype,
        "normalize",
        0,
        Arc::new(|_| Ok(Value::String(this_text()))),
    );
    method(
        prototype,
        "isWellFormed",
        0,
        Arc::new(|_| Ok(Value::Boolean(true))),
    );
    method(
        prototype,
        "toWellFormed",
        0,
        Arc::new(|_| Ok(Value::String(this_text()))),
    );
    method(
        prototype,
        "toLocaleLowerCase",
        0,
        Arc::new(|_| Ok(Value::String(this_text().to_lowercase()))),
    );
    method(
        prototype,
        "toLocaleUpperCase",
        0,
        Arc::new(|_| Ok(Value::String(this_text().to_uppercase()))),
    );
    method(
        prototype,
        "@@iterator",
        0,
        Arc::new(|_| {
            let characters: Vec<Value> = this_text()
                .chars()
                .map(|character| Value::String(character.to_string()))
                .collect();
            Ok(array_iterator(
                array_from_values(characters),
                IteratorKind::Values,
            ))
        }),
    );
}

/// Installs `String.fromCharCode`, `String.fromCodePoint`, and `String.raw`
/// on the `String` constructor.
pub(super) fn install_string_statics(constructor: &Function) {
    let statics = |name: &str, body: HostFunction| {
        let method = Function::from_host(name, body);
        method.set_own("length", Value::Number(1.0));
        constructor.set_own(name, Value::Function(method));
    };
    statics(
        "fromCharCode",
        Arc::new(|args| {
            let units: Vec<u16> = args
                .iter()
                .map(|value| super::conversions::to_uint32(value) as u16)
                .collect();
            Ok(Value::String(String::from_utf16_lossy(&units)))
        }),
    );
    statics(
        "fromCodePoint",
        Arc::new(|args| {
            let mut text = String::new();
            for value in args {
                let number = to_number(value);
                let character = (number.fract() == 0.0 && number >= 0.0)
                    .then(|| char::from_u32(number as u32))
                    .flatten()
                    .ok_or_else(|| {
                        range_error(&format!("Invalid code point {}", number_to_string(number)))
                    })?;
                text.push(character);
            }
            Ok(Value::String(text))
        }),
    );
    statics(
        "raw",
        Arc::new(|args| {
            let strings = super::intrinsics::get_value_property(&argument(args, 0), "raw")?;
            let parts = super::array_methods::elements(&strings)?;
            let mut text = String::new();
            for (index, part) in parts.iter().enumerate() {
                text.push_str(&to_js_string(part));
                if index + 1 < parts.len()
                    && let Some(substitution) = args.get(index + 1)
                {
                    text.push_str(&to_js_string(substitution));
                }
            }
            Ok(Value::String(text))
        }),
    );
}

/// Formats `number` in `radix` (2 to 36), as `Number.prototype.toString`
/// does. Fractions are written with up to 52 digits.
pub(crate) fn number_to_radix_string(number: f64, radix: u32) -> String {
    if radix == 10 || !number.is_finite() {
        return number_to_string(number);
    }
    let negative = number < 0.0;
    let mut value = number.abs();
    let mut integer = value.trunc();
    value -= integer;
    let mut digits = Vec::new();
    if integer == 0.0 {
        digits.push('0');
    }
    while integer >= 1.0 {
        let digit = (integer % f64::from(radix)) as u32;
        digits.push(char::from_digit(digit, radix).unwrap_or('0'));
        integer = (integer / f64::from(radix)).trunc();
    }
    digits.reverse();
    let mut text: String = digits.into_iter().collect();
    if value > 0.0 {
        text.push('.');
        let mut count = 0;
        while value > 0.0 && count < 52 {
            value *= f64::from(radix);
            let digit = value.trunc() as u32;
            text.push(char::from_digit(digit, radix).unwrap_or('0'));
            value -= f64::from(digit);
            count += 1;
        }
    }
    if negative { format!("-{text}") } else { text }
}

fn this_number() -> f64 {
    match host_this() {
        Value::Number(number) => number,
        other => to_number(&other),
    }
}

/// Installs the number methods not provided by `primitives`:
/// `toString(radix)`, `toPrecision`, `toExponential`, and
/// `toLocaleString`.
pub(super) fn install_number_methods(prototype: &Object) {
    method(
        prototype,
        "toString",
        1,
        Arc::new(|args| {
            let radix = match args.first() {
                None | Some(Value::Undefined) => 10,
                Some(value) => to_integer(value),
            };
            if !(2..=36).contains(&radix) {
                return Err(range_error("toString() radix must be between 2 and 36"));
            }
            Ok(Value::String(number_to_radix_string(
                this_number(),
                radix as u32,
            )))
        }),
    );
    method(
        prototype,
        "toLocaleString",
        0,
        Arc::new(|_| Ok(Value::String(number_to_string(this_number())))),
    );
    method(
        prototype,
        "toPrecision",
        1,
        Arc::new(|args| {
            let number = this_number();
            let precision = match args.first() {
                None | Some(Value::Undefined) => {
                    return Ok(Value::String(number_to_string(number)));
                }
                Some(value) => to_integer(value),
            };
            if !number.is_finite() {
                return Ok(Value::String(number_to_string(number)));
            }
            if !(1..=100).contains(&precision) {
                return Err(range_error(
                    "toPrecision() argument must be between 1 and 100",
                ));
            }
            let precision = precision as usize;
            let exponent = if number == 0.0 {
                0
            } else {
                number.abs().log10().floor() as i64
            };
            if exponent < -6 || exponent >= precision as i64 {
                let formatted = format!("{:.*e}", precision - 1, number);
                return Ok(Value::String(js_exponent(&formatted)));
            }
            let decimals = (precision as i64 - 1 - exponent).max(0) as usize;
            Ok(Value::String(format!("{number:.decimals$}")))
        }),
    );
    method(
        prototype,
        "toExponential",
        1,
        Arc::new(|args| {
            let number = this_number();
            if !number.is_finite() {
                return Ok(Value::String(number_to_string(number)));
            }
            let formatted = match args.first() {
                None | Some(Value::Undefined) => format!("{number:e}"),
                Some(value) => {
                    let digits = to_integer(value);
                    if !(0..=100).contains(&digits) {
                        return Err(range_error(
                            "toExponential() argument must be between 0 and 100",
                        ));
                    }
                    format!("{:.*e}", digits as usize, number)
                }
            };
            Ok(Value::String(js_exponent(&formatted)))
        }),
    );
}

/// Rewrites Rust's `1.5e3` / `1.5e-3` exponent form as JavaScript's
/// `1.5e+3` / `1.5e-3`.
fn js_exponent(formatted: &str) -> String {
    match formatted.split_once('e') {
        Some((mantissa, exponent)) if !exponent.starts_with('-') => {
            format!("{mantissa}e+{exponent}")
        }
        _ => formatted.to_owned(),
    }
}

/// Installs the `Number` constants and the predicates and parsers that
/// `primitives` does not provide.
pub(super) fn install_number_statics(constructor: &Function) {
    for (name, value) in [
        ("MAX_SAFE_INTEGER", 9_007_199_254_740_991.0),
        ("MIN_SAFE_INTEGER", -9_007_199_254_740_991.0),
        ("EPSILON", f64::EPSILON),
        ("MAX_VALUE", f64::MAX),
        ("MIN_VALUE", 5e-324),
        ("POSITIVE_INFINITY", f64::INFINITY),
        ("NEGATIVE_INFINITY", f64::NEG_INFINITY),
        ("NaN", f64::NAN),
    ] {
        constructor.set_read_only_property(name, Value::Number(value));
    }
    let is_integer = Function::from_host(
        "isInteger",
        Arc::new(|args| {
            Ok(Value::Boolean(matches!(
                args.first(),
                Some(Value::Number(number)) if number.is_finite() && number.fract() == 0.0
            )))
        }),
    );
    is_integer.set_own("length", Value::Number(1.0));
    constructor.set_own("isInteger", Value::Function(is_integer));
    for name in ["parseFloat", "parseInt"] {
        if let Some(function) = super::global_functions::value(name) {
            constructor.set_own(name, function);
        }
    }
}
