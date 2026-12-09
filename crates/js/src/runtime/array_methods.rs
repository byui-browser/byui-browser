//! The `Array` constructor and `Array.prototype` methods.
//!
//! Methods read their receiver through [`host_this`], so they work on real
//! arrays and, like JavaScript's generic array methods, on array-like
//! objects such as `arguments` or `{ length: 2, 0: 'a', 1: 'b' }` and on
//! strings (`Array.prototype.map.call('ab', f)`). Callbacks run through
//! [`call_function`], so bytecode callbacks see the realm's globals.
//!
//! Limitations: holes are skipped by the iteration methods only when the
//! receiver is a real array (`contains_key` is false for a hole); array-like
//! objects treat every index below `length` as present. `sort` is a stable
//! merge sort, as the specification requires. `copyWithin`, `toSorted`,
//! `toSpliced`, and `with` are not provided.

use std::sync::{Arc, Mutex, OnceLock};

use super::array::{MAX_ARRAY_LENGTH, array_len, set_array_property};
use super::conversions::{strict_equals, to_js_string, to_number};
use super::intrinsics::{
    array_prototype, call_function, get_value_property, range_error, set_value_property, type_error,
};
use super::{Function, Object, host_this};
use crate::{HostFunction, JsResult, Value};

/// Creates a JavaScript array holding `values` in order.
pub(crate) fn array_from_values(values: Vec<Value>) -> Value {
    let array = Object::new();
    let length = values.len();
    for (index, value) in values.into_iter().enumerate() {
        array.set(index.to_string(), value);
    }
    array.set("length", Value::Number(length as f64));
    Value::Array(array)
}

/// The `length` of an array or array-like value, clamped to
/// [`MAX_ARRAY_LENGTH`].
pub(crate) fn length_of(target: &Value) -> JsResult<usize> {
    let length = match target {
        Value::Array(array) => return Ok(array_len(array)),
        Value::String(text) => return Ok(text.chars().count()),
        Value::Undefined | Value::Null => {
            return Err(type_error(
                "Array.prototype method called on null or undefined",
            ));
        }
        other => to_number(&get_value_property(other, "length")?),
    };
    if length.is_nan() || length <= 0.0 {
        return Ok(0);
    }
    Ok((length.trunc() as usize).min(MAX_ARRAY_LENGTH))
}

/// Reads element `index` of an array or array-like value.
pub(crate) fn element(target: &Value, index: usize) -> JsResult<Value> {
    get_value_property(target, &index.to_string())
}

/// Whether element `index` exists (is not a hole) for iteration methods.
fn has_element(target: &Value, index: usize) -> bool {
    match target {
        Value::Array(array) => {
            array.contains_key(&index.to_string()) || array.prototype().is_some()
        }
        _ => true,
    }
}

/// Every element of an array-like value, holes read as `undefined`.
pub(crate) fn elements(target: &Value) -> JsResult<Vec<Value>> {
    (0..length_of(target)?)
        .map(|index| element(target, index))
        .collect()
}

fn set_length(target: &Value, length: usize) -> JsResult<()> {
    set_value_property(target, "length".into(), Value::Number(length as f64))
}

fn set_element(target: &Value, index: usize, value: Value) -> JsResult<()> {
    set_value_property(target, index.to_string(), value)
}

fn delete_element(target: &Value, index: usize) -> JsResult<()> {
    match target {
        Value::Array(array) | Value::Object(array) => {
            array.delete_own(&index.to_string())?;
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Replaces the contents of `target` with `values`, setting `length`.
fn replace_all(target: &Value, values: Vec<Value>) -> JsResult<()> {
    let old_length = length_of(target)?;
    let new_length = values.len();
    for (index, value) in values.into_iter().enumerate() {
        set_element(target, index, value)?;
    }
    for index in new_length..old_length {
        delete_element(target, index)?;
    }
    set_length(target, new_length)
}

fn argument(args: &[Value], index: usize) -> Value {
    args.get(index).cloned().unwrap_or(Value::Undefined)
}

/// `ToIntegerOrInfinity`, saturated to `i64`.
pub(crate) fn to_integer(value: &Value) -> i64 {
    let number = to_number(value);
    if number.is_nan() {
        0
    } else if number == f64::INFINITY {
        i64::MAX
    } else if number == f64::NEG_INFINITY {
        i64::MIN
    } else {
        number.trunc() as i64
    }
}

/// Resolves a relative index argument (negative counts from the end)
/// against `length`, clamped to `0..=length`. A missing argument is
/// `default`.
pub(crate) fn relative_index(value: Option<&Value>, length: usize, default: usize) -> usize {
    match value {
        None | Some(Value::Undefined) => default,
        Some(value) => {
            let index = to_integer(value);
            if index < 0 {
                (length as i64).saturating_add(index).max(0) as usize
            } else {
                (index as u64).min(length as u64) as usize
            }
        }
    }
}

fn callback(args: &[Value], method: &str) -> JsResult<Function> {
    match args.first() {
        Some(Value::Function(function)) => Ok(function.clone()),
        _ => Err(type_error(&format!(
            "Array.prototype.{method} callback is not a function"
        ))),
    }
}

/// `SameValueZero`, used by `includes`.
pub(crate) fn same_value_zero(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) if a.is_nan() && b.is_nan() => true,
        _ => strict_equals(left, right),
    }
}

fn method(prototype: &Object, name: &str, length: usize, function: HostFunction) -> Function {
    let function = Function::from_host(name, function);
    function.set_own("length", Value::Number(length as f64));
    prototype.set(name, Value::Function(function.clone()));
    prototype.set_enumerable(name, false);
    function
}

/// Calls `f(element, index, target)` for each present element in order,
/// stopping early when `visit` returns `Some`.
fn each<T>(
    target: &Value,
    function: &Function,
    this: &Value,
    mut visit: impl FnMut(usize, Value, Value) -> Option<T>,
) -> JsResult<Option<T>> {
    let length = length_of(target)?;
    for index in 0..length {
        if !has_element(target, index) {
            continue;
        }
        let value = element(target, index)?;
        let result = call_function(
            function,
            this.clone(),
            &[value.clone(), Value::Number(index as f64), target.clone()],
        )?;
        if let Some(found) = visit(index, value, result) {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// Installs every `Array.prototype` method on `prototype`.
pub(super) fn install_prototype(prototype: &Object) {
    prototype.set("length", Value::Number(0.0));
    prototype.set_enumerable("length", false);
    install_mutators(prototype);
    install_accessors(prototype);
    install_iteration(prototype);
    install_iterators(prototype);
}

fn install_mutators(prototype: &Object) {
    method(
        prototype,
        "push",
        1,
        Arc::new(|args| {
            let target = host_this();
            let mut length = length_of(&target)?;
            for value in args {
                if let Value::Array(array) = &target {
                    set_array_property(array, &length.to_string(), value.clone())?;
                } else {
                    set_element(&target, length, value.clone())?;
                }
                length += 1;
            }
            set_length(&target, length)?;
            Ok(Value::Number(length as f64))
        }),
    );
    method(
        prototype,
        "pop",
        0,
        Arc::new(|_| {
            let target = host_this();
            let length = length_of(&target)?;
            if length == 0 {
                set_length(&target, 0)?;
                return Ok(Value::Undefined);
            }
            let value = element(&target, length - 1)?;
            delete_element(&target, length - 1)?;
            set_length(&target, length - 1)?;
            Ok(value)
        }),
    );
    method(
        prototype,
        "shift",
        0,
        Arc::new(|_| {
            let target = host_this();
            let mut values = elements(&target)?;
            if values.is_empty() {
                set_length(&target, 0)?;
                return Ok(Value::Undefined);
            }
            let first = values.remove(0);
            replace_all(&target, values)?;
            Ok(first)
        }),
    );
    method(
        prototype,
        "unshift",
        1,
        Arc::new(|args| {
            let target = host_this();
            let mut values = args.to_vec();
            values.extend(elements(&target)?);
            if values.len() > MAX_ARRAY_LENGTH {
                return Err(range_error("Invalid array length"));
            }
            let length = values.len();
            replace_all(&target, values)?;
            Ok(Value::Number(length as f64))
        }),
    );
    method(
        prototype,
        "splice",
        2,
        Arc::new(|args| {
            let target = host_this();
            let mut values = elements(&target)?;
            let length = values.len();
            let start = relative_index(args.first(), length, 0);
            let delete_count = match args.len() {
                0 => 0,
                1 => length - start,
                _ => to_integer(&args[1]).clamp(0, (length - start) as i64) as usize,
            };
            let inserted = args.iter().skip(2).cloned();
            let removed: Vec<Value> = values
                .splice(start..start + delete_count, inserted)
                .collect();
            if values.len() > MAX_ARRAY_LENGTH {
                return Err(range_error("Invalid array length"));
            }
            replace_all(&target, values)?;
            Ok(array_from_values(removed))
        }),
    );
    method(
        prototype,
        "reverse",
        0,
        Arc::new(|_| {
            let target = host_this();
            let mut values = elements(&target)?;
            values.reverse();
            replace_all(&target, values)?;
            Ok(target)
        }),
    );
    method(
        prototype,
        "sort",
        1,
        Arc::new(|args| {
            let target = host_this();
            let comparator = match args.first() {
                None | Some(Value::Undefined) => None,
                Some(Value::Function(function)) => Some(function.clone()),
                Some(_) => {
                    return Err(type_error(
                        "The comparison function must be either a function or undefined",
                    ));
                }
            };
            let values = elements(&target)?;
            let sorted = sort_values(values, comparator.as_ref())?;
            replace_all(&target, sorted)?;
            Ok(target)
        }),
    );
    method(
        prototype,
        "fill",
        1,
        Arc::new(|args| {
            let target = host_this();
            let length = length_of(&target)?;
            let value = argument(args, 0);
            let start = relative_index(args.get(1), length, 0);
            let end = relative_index(args.get(2), length, length);
            for index in start..end.max(start) {
                set_element(&target, index, value.clone())?;
            }
            Ok(target)
        }),
    );
}

/// Sorts with a fallible comparator: a stable merge sort that never panics
/// on inconsistent comparisons. `undefined` sorts last without calling the
/// comparator, as the specification requires.
pub(crate) fn sort_values(
    values: Vec<Value>,
    comparator: Option<&Function>,
) -> JsResult<Vec<Value>> {
    let (mut defined, undefined): (Vec<Value>, Vec<Value>) = values
        .into_iter()
        .partition(|value| *value != Value::Undefined);
    let mut compare = |left: &Value, right: &Value| -> JsResult<bool> {
        // Returns whether `right` must come before `left`.
        match comparator {
            Some(function) => {
                let result =
                    call_function(function, Value::Undefined, &[left.clone(), right.clone()])?;
                Ok(to_number(&result) > 0.0)
            }
            None => {
                let (left, right) = (to_js_string(left), to_js_string(right));
                Ok(left.encode_utf16().gt(right.encode_utf16()))
            }
        }
    };
    merge_sort(&mut defined, &mut compare)?;
    defined.extend(undefined);
    Ok(defined)
}

fn merge_sort(
    values: &mut Vec<Value>,
    after: &mut impl FnMut(&Value, &Value) -> JsResult<bool>,
) -> JsResult<()> {
    if values.len() <= 1 {
        return Ok(());
    }
    let mut right = values.split_off(values.len() / 2);
    merge_sort(values, after)?;
    merge_sort(&mut right, after)?;
    let left = std::mem::take(values);
    let mut merged = Vec::with_capacity(left.len() + right.len());
    let (mut left, mut right) = (left.into_iter().peekable(), right.into_iter().peekable());
    while let (Some(l), Some(r)) = (left.peek(), right.peek()) {
        if after(l, r)? {
            merged.push(right.next().expect("peeked"));
        } else {
            merged.push(left.next().expect("peeked"));
        }
    }
    merged.extend(left);
    merged.extend(right);
    *values = merged;
    Ok(())
}

fn install_accessors(prototype: &Object) {
    let join = |target: &Value, separator: &str| -> JsResult<String> {
        let mut parts = Vec::new();
        for value in elements(target)? {
            parts.push(match value {
                Value::Undefined | Value::Null => String::new(),
                other => to_js_string(&other),
            });
        }
        Ok(parts.join(separator))
    };
    method(
        prototype,
        "join",
        1,
        Arc::new(move |args| {
            let separator = match args.first() {
                None | Some(Value::Undefined) => ",".to_owned(),
                Some(value) => to_js_string(value),
            };
            Ok(Value::String(join(&host_this(), &separator)?))
        }),
    );
    for name in ["toString", "toLocaleString"] {
        method(
            prototype,
            name,
            0,
            Arc::new(move |_| Ok(Value::String(join(&host_this(), ",")?))),
        );
    }
    method(
        prototype,
        "slice",
        2,
        Arc::new(|args| {
            let target = host_this();
            let length = length_of(&target)?;
            let start = relative_index(args.first(), length, 0);
            let end = relative_index(args.get(1), length, length);
            let mut values = Vec::new();
            for index in start..end.max(start) {
                values.push(element(&target, index)?);
            }
            Ok(array_from_values(values))
        }),
    );
    method(
        prototype,
        "concat",
        1,
        Arc::new(|args| {
            let mut values = Vec::new();
            for item in std::iter::once(host_this()).chain(args.iter().cloned()) {
                match &item {
                    Value::Array(_) => values.extend(elements(&item)?),
                    _ => values.push(item),
                }
                if values.len() > MAX_ARRAY_LENGTH {
                    return Err(range_error("Invalid array length"));
                }
            }
            Ok(array_from_values(values))
        }),
    );
    method(
        prototype,
        "indexOf",
        1,
        Arc::new(|args| {
            let target = host_this();
            let length = length_of(&target)?;
            let search = argument(args, 0);
            let start = relative_index(args.get(1), length, 0);
            for index in start..length {
                if has_element(&target, index) && strict_equals(&element(&target, index)?, &search)
                {
                    return Ok(Value::Number(index as f64));
                }
            }
            Ok(Value::Number(-1.0))
        }),
    );
    method(
        prototype,
        "lastIndexOf",
        1,
        Arc::new(|args| {
            let target = host_this();
            let length = length_of(&target)?;
            if length == 0 {
                return Ok(Value::Number(-1.0));
            }
            let search = argument(args, 0);
            let from = match args.get(1) {
                None => length as i64 - 1,
                Some(value) => {
                    let index = to_integer(value);
                    if index < 0 {
                        length as i64 + index
                    } else {
                        index.min(length as i64 - 1)
                    }
                }
            };
            let mut index = from;
            while index >= 0 {
                let position = index as usize;
                if has_element(&target, position)
                    && strict_equals(&element(&target, position)?, &search)
                {
                    return Ok(Value::Number(index as f64));
                }
                index -= 1;
            }
            Ok(Value::Number(-1.0))
        }),
    );
    method(
        prototype,
        "includes",
        1,
        Arc::new(|args| {
            let target = host_this();
            let length = length_of(&target)?;
            let search = argument(args, 0);
            let start = relative_index(args.get(1), length, 0);
            for index in start..length {
                if same_value_zero(&element(&target, index)?, &search) {
                    return Ok(Value::Boolean(true));
                }
            }
            Ok(Value::Boolean(false))
        }),
    );
    method(
        prototype,
        "at",
        1,
        Arc::new(|args| {
            let target = host_this();
            let length = length_of(&target)? as i64;
            let index = to_integer(&argument(args, 0));
            let index = if index < 0 { length + index } else { index };
            if index < 0 || index >= length {
                return Ok(Value::Undefined);
            }
            element(&target, index as usize)
        }),
    );
    method(
        prototype,
        "flat",
        0,
        Arc::new(|args| {
            let depth = match args.first() {
                None | Some(Value::Undefined) => 1,
                Some(value) => to_integer(value).max(0),
            };
            let mut values = Vec::new();
            flatten_into(&mut values, &host_this(), depth)?;
            Ok(array_from_values(values))
        }),
    );
}

fn flatten_into(output: &mut Vec<Value>, source: &Value, depth: i64) -> JsResult<()> {
    let length = length_of(source)?;
    for index in 0..length {
        if !has_element(source, index) {
            continue;
        }
        let value = element(source, index)?;
        if depth > 0 && matches!(value, Value::Array(_)) {
            flatten_into(output, &value, depth - 1)?;
        } else {
            output.push(value);
        }
        if output.len() > MAX_ARRAY_LENGTH {
            return Err(range_error("Invalid array length"));
        }
    }
    Ok(())
}

fn install_iteration(prototype: &Object) {
    method(
        prototype,
        "forEach",
        1,
        Arc::new(|args| {
            let function = callback(args, "forEach")?;
            each::<()>(&host_this(), &function, &argument(args, 1), |_, _, _| None)?;
            Ok(Value::Undefined)
        }),
    );
    method(
        prototype,
        "map",
        1,
        Arc::new(|args| {
            let function = callback(args, "map")?;
            let target = host_this();
            let result = Object::new();
            result.set("length", Value::Number(length_of(&target)? as f64));
            each::<()>(
                &target,
                &function,
                &argument(args, 1),
                |index, _, mapped| {
                    result.set(index.to_string(), mapped);
                    None
                },
            )?;
            Ok(Value::Array(result))
        }),
    );
    method(
        prototype,
        "filter",
        1,
        Arc::new(|args| {
            let function = callback(args, "filter")?;
            let mut kept = Vec::new();
            each::<()>(
                &host_this(),
                &function,
                &argument(args, 1),
                |_, value, keep| {
                    if super::conversions::is_truthy(&keep) {
                        kept.push(value);
                    }
                    None
                },
            )?;
            Ok(array_from_values(kept))
        }),
    );
    method(
        prototype,
        "flatMap",
        1,
        Arc::new(|args| {
            let function = callback(args, "flatMap")?;
            let mut mapped = Vec::new();
            each::<()>(
                &host_this(),
                &function,
                &argument(args, 1),
                |_, _, value| {
                    mapped.push(value);
                    None
                },
            )?;
            let mut values = Vec::new();
            for value in mapped {
                if matches!(value, Value::Array(_)) {
                    flatten_into(&mut values, &value, 0)?;
                } else {
                    values.push(value);
                }
            }
            Ok(array_from_values(values))
        }),
    );
    method(
        prototype,
        "some",
        1,
        Arc::new(|args| {
            let function = callback(args, "some")?;
            let found = each(
                &host_this(),
                &function,
                &argument(args, 1),
                |_, _, result| super::conversions::is_truthy(&result).then_some(()),
            )?;
            Ok(Value::Boolean(found.is_some()))
        }),
    );
    method(
        prototype,
        "every",
        1,
        Arc::new(|args| {
            let function = callback(args, "every")?;
            let failed = each(
                &host_this(),
                &function,
                &argument(args, 1),
                |_, _, result| (!super::conversions::is_truthy(&result)).then_some(()),
            )?;
            Ok(Value::Boolean(failed.is_none()))
        }),
    );
    for (name, from_end, want_index) in [
        ("find", false, false),
        ("findIndex", false, true),
        ("findLast", true, false),
        ("findLastIndex", true, true),
    ] {
        method(
            prototype,
            name,
            1,
            Arc::new(move |args| {
                let function = callback(args, name)?;
                let target = host_this();
                let this = argument(args, 1);
                let length = length_of(&target)?;
                let indices: Box<dyn Iterator<Item = usize>> = if from_end {
                    Box::new((0..length).rev())
                } else {
                    Box::new(0..length)
                };
                for index in indices {
                    let value = element(&target, index)?;
                    let result = call_function(
                        &function,
                        this.clone(),
                        &[value.clone(), Value::Number(index as f64), target.clone()],
                    )?;
                    if super::conversions::is_truthy(&result) {
                        return Ok(if want_index {
                            Value::Number(index as f64)
                        } else {
                            value
                        });
                    }
                }
                Ok(if want_index {
                    Value::Number(-1.0)
                } else {
                    Value::Undefined
                })
            }),
        );
    }
    for (name, from_end) in [("reduce", false), ("reduceRight", true)] {
        method(
            prototype,
            name,
            1,
            Arc::new(move |args| {
                let function = callback(args, name)?;
                let target = host_this();
                let length = length_of(&target)?;
                let mut indices: Box<dyn Iterator<Item = usize>> = if from_end {
                    Box::new((0..length).rev())
                } else {
                    Box::new(0..length)
                };
                let mut accumulator = if args.len() >= 2 {
                    args[1].clone()
                } else {
                    loop {
                        match indices.next() {
                            Some(index) if has_element(&target, index) => {
                                break element(&target, index)?;
                            }
                            Some(_) => {}
                            None => {
                                return Err(type_error(
                                    "Reduce of empty array with no initial value",
                                ));
                            }
                        }
                    }
                };
                for index in indices {
                    if !has_element(&target, index) {
                        continue;
                    }
                    let value = element(&target, index)?;
                    accumulator = call_function(
                        &function,
                        Value::Undefined,
                        &[
                            accumulator,
                            value,
                            Value::Number(index as f64),
                            target.clone(),
                        ],
                    )?;
                }
                Ok(accumulator)
            }),
        );
    }
}

/// What an array iterator yields for each index.
#[derive(Clone, Copy)]
pub(crate) enum IteratorKind {
    /// The index.
    Keys,
    /// The element.
    Values,
    /// A `[index, element]` pair.
    Entries,
}

/// Creates an iterator object over `target` that reads elements lazily, so
/// elements appended during iteration are visited. It has `next()` and a
/// `Symbol.iterator` method returning itself.
pub(crate) fn array_iterator(target: Value, kind: IteratorKind) -> Value {
    let position = Arc::new(Mutex::new(0usize));
    let iterator = Object::new();
    iterator.set_method(
        "next",
        Arc::new(move |_| {
            let mut index = position.lock().unwrap_or_else(|e| e.into_inner());
            let result = Object::new();
            if *index >= length_of(&target)? {
                // Stay exhausted even if the array grows later.
                *index = usize::MAX;
                result.set("value", Value::Undefined);
                result.set("done", Value::Boolean(true));
                return Ok(Value::Object(result));
            }
            let current = *index;
            *index += 1;
            let value = match kind {
                IteratorKind::Keys => Value::Number(current as f64),
                IteratorKind::Values => element(&target, current)?,
                IteratorKind::Entries => array_from_values(vec![
                    Value::Number(current as f64),
                    element(&target, current)?,
                ]),
            };
            result.set("value", value);
            result.set("done", Value::Boolean(false));
            Ok(Value::Object(result))
        }),
    );
    iterator.set_method("@@iterator", Arc::new(|_| Ok(host_this())));
    iterator.set_enumerable("next", false);
    iterator.set_enumerable("@@iterator", false);
    Value::Object(iterator)
}

fn install_iterators(prototype: &Object) {
    method(
        prototype,
        "keys",
        0,
        Arc::new(|_| Ok(array_iterator(host_this(), IteratorKind::Keys))),
    );
    method(
        prototype,
        "entries",
        0,
        Arc::new(|_| Ok(array_iterator(host_this(), IteratorKind::Entries))),
    );
    let values = method(
        prototype,
        "values",
        0,
        Arc::new(|_| Ok(array_iterator(host_this(), IteratorKind::Values))),
    );
    prototype.set("@@iterator", Value::Function(values));
    prototype.set_enumerable("@@iterator", false);
}

/// Collects the values of any iterable or array-like value, for
/// `Array.from` and similar built-ins: arrays, strings, objects with a
/// `Symbol.iterator` method, and finally objects with a `length`.
pub(crate) fn iterable_values(source: &Value) -> JsResult<Vec<Value>> {
    match source {
        Value::Array(_) | Value::String(_) => super::spread_values(source),
        Value::Object(object) if object.get_property("@@iterator")?.is_some() => {
            super::spread_values(source)
        }
        Value::Undefined | Value::Null => Err(type_error("value is not iterable")),
        other => elements(other),
    }
}

/// The shared `Array` constructor with `isArray`, `from`, and `of`.
pub(crate) fn array_constructor() -> Function {
    static CONSTRUCTOR: OnceLock<Function> = OnceLock::new();
    CONSTRUCTOR.get_or_init(build_array_constructor).clone()
}

fn build_array_constructor() -> Function {
    let create: HostFunction = Arc::new(|args| {
        if let [Value::Number(length)] = args {
            if length.fract() != 0.0 || *length < 0.0 || *length > MAX_ARRAY_LENGTH as f64 {
                return Err(range_error("Invalid array length"));
            }
            let array = Object::new();
            array.set("length", Value::Number(*length));
            return Ok(Value::Array(array));
        }
        Ok(array_from_values(args.to_vec()))
    });
    let function = Function::from_host_constructor("Array", create.clone(), create);
    function.set_own("length", Value::Number(1.0));
    function.set_own("prototype", Value::Object(array_prototype()));
    array_prototype().set("constructor", Value::Function(function.clone()));
    array_prototype().set_enumerable("constructor", false);
    let statics = |name: &str, length: usize, body: HostFunction| {
        let method = Function::from_host(name, body);
        method.set_own("length", Value::Number(length as f64));
        function.set_own(name, Value::Function(method));
    };
    statics(
        "isArray",
        1,
        Arc::new(|args| {
            Ok(Value::Boolean(matches!(
                args.first(),
                Some(Value::Array(_))
            )))
        }),
    );
    statics(
        "of",
        0,
        Arc::new(|args| Ok(array_from_values(args.to_vec()))),
    );
    statics(
        "from",
        1,
        Arc::new(|args| {
            let values = iterable_values(&argument(args, 0))?;
            let values = match args.get(1) {
                None | Some(Value::Undefined) => values,
                Some(Value::Function(map)) => {
                    let this = argument(args, 2);
                    let mut mapped = Vec::with_capacity(values.len());
                    for (index, value) in values.into_iter().enumerate() {
                        mapped.push(call_function(
                            map,
                            this.clone(),
                            &[value, Value::Number(index as f64)],
                        )?);
                    }
                    mapped
                }
                Some(_) => return Err(type_error("Array.from: mapper is not a function")),
            };
            Ok(array_from_values(values))
        }),
    );
    function
}
