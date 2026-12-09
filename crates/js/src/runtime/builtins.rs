//! ECMAScript built-ins that do not depend on browser host APIs.

use std::sync::{Arc, Mutex, OnceLock};

use crate::{Function, JsError, JsResult, Object, Value};

/// Installs the standard-library objects supported by the engine.
pub(super) fn install(state: &super::GlobalState) {
    super::core::install(state);
    super::primitives::install(state);
    super::errors::install(state);
    state.install_host("RegExp", Value::Function(super::regexp::constructor()));

    state.install_host("Symbol", Value::Function(symbol_constructor()));
    state.install_host("ArrayBuffer", Value::Function(array_buffer_constructor()));
    state.install_host("Uint8Array", Value::Function(uint8_array_constructor()));
    for name in [
        "Int8Array",
        "Uint16Array",
        "Uint32Array",
        "Uint8ClampedArray",
    ] {
        state.install_host(name, Value::Function(typed_array_constructor(name)));
    }
    state.install_host("TextEncoder", Value::Function(text_encoder_constructor()));

    state.install_host("Reflect", Value::Object(reflect_namespace()));
    for name in EXTRA_GLOBALS {
        if let Some(value) = extra_value(name) {
            state.install_host(name, value);
        }
    }
    state.install_global_this();
}

fn reflect_namespace() -> Object {
    let reflect = Object::new();
    reflect.set_method(
        "get",
        Arc::new(|args| {
            let object = object_argument(args, 0)?;
            let key = property_key(args.get(1).unwrap_or(&Value::Undefined));
            Ok(object.get_property(&key)?.unwrap_or(Value::Undefined))
        }),
    );
    reflect.set_method(
        "set",
        Arc::new(|args| {
            let object = object_argument(args, 0)?;
            let key = property_key(args.get(1).unwrap_or(&Value::Undefined));
            let value = args.get(2).cloned().unwrap_or(Value::Undefined);
            object.set_property(key, value)?;
            Ok(Value::Boolean(true))
        }),
    );
    reflect.set_method(
        "has",
        Arc::new(|args| {
            let object = object_argument(args, 0)?;
            let key = property_key(args.get(1).unwrap_or(&Value::Undefined));
            Ok(Value::Boolean(object.get_property(&key)?.is_some()))
        }),
    );
    reflect.set_method(
        "deleteProperty",
        Arc::new(|args| {
            let object = object_argument(args, 0)?;
            let key = property_key(args.get(1).unwrap_or(&Value::Undefined));
            let existed = object.get_property(&key)?.is_some();
            object.remove(&key);
            Ok(Value::Boolean(existed))
        }),
    );
    reflect.set_method(
        "apply",
        Arc::new(|args| {
            let Some(Value::Function(target)) = args.first() else {
                return Err(super::intrinsics::type_error(
                    "Reflect.apply target is not a function",
                ));
            };
            let this = args.get(1).cloned().unwrap_or(Value::Undefined);
            let arguments: Vec<Value> = match args.get(2) {
                Some(Value::Array(list) | Value::Object(list)) => {
                    let length = match list.get("length") {
                        Some(Value::Number(length)) if length > 0.0 => length as usize,
                        _ => 0,
                    };
                    (0..length)
                        .map(|index| list.get(&index.to_string()).unwrap_or(Value::Undefined))
                        .collect()
                }
                _ => {
                    return Err(super::intrinsics::type_error(
                        "Reflect.apply argumentsList must be an array-like object",
                    ));
                }
            };
            super::intrinsics::call_function(target, this, &arguments)
        }),
    );
    reflect.set_method(
        "construct",
        Arc::new(|args| {
            let Some(Value::Function(constructor)) = args.first() else {
                return Err(JsError::new(
                    "Reflect.construct target is not a constructor",
                ));
            };
            let arguments = match args.get(1) {
                None | Some(Value::Undefined) => Vec::new(),
                Some(Value::Array(array)) => (0..array
                    .get("length")
                    .and_then(|v| match v {
                        Value::Number(n) => Some(n as usize),
                        _ => None,
                    })
                    .unwrap_or(0))
                    .map(|i| array.get(&i.to_string()).unwrap_or(Value::Undefined))
                    .collect(),
                _ => {
                    return Err(JsError::new(
                        "Reflect.construct argumentsList must be an array",
                    ));
                }
            };
            constructor.construct(&arguments)
        }),
    );
    reflect.set_method(
        "decorate",
        Arc::new(|args| {
            let Some(Value::Array(decorators)) = args.first() else {
                return Err(JsError::new(
                    "Reflect.decorate requires an array of decorators",
                ));
            };
            let target = object_argument(args, 1)?;
            let key = args.get(2).map(property_key);
            let descriptor = args.get(3).cloned().unwrap_or(Value::Undefined);
            let len = decorators
                .get("length")
                .and_then(|v| match v {
                    Value::Number(n) => Some(n as usize),
                    _ => None,
                })
                .unwrap_or(0);
            let mut result = Value::Object(target.clone());
            for index in (0..len).rev() {
                let Some(Value::Function(decorator)) = decorators.get(&index.to_string()) else {
                    return Err(JsError::new("Decorator is not callable"));
                };
                let call_args = match &key {
                    Some(key) => vec![
                        result.clone(),
                        Value::String(key.clone()),
                        descriptor.clone(),
                    ],
                    None => vec![result.clone()],
                };
                let decorated = decorator.call(&call_args)?;
                if !matches!(decorated, Value::Undefined | Value::Null) {
                    result = decorated;
                }
            }
            Ok(result)
        }),
    );
    reflect.set_method(
        "metadata",
        Arc::new(|args| {
            let metadata_key = property_key(args.first().unwrap_or(&Value::Undefined));
            let metadata_value = args.get(1).cloned().unwrap_or(Value::Undefined);
            Ok(Value::Function(Function::from_host(
                "metadata",
                Arc::new(move |decorator_args| {
                    let target = object_argument(decorator_args, 0)?;
                    let property = decorator_args.get(1).map(property_key).unwrap_or_default();
                    let bag_key = format!("__metadata:{property}:{metadata_key}");
                    target.set_property(bag_key, metadata_value.clone())?;
                    Ok(Value::Undefined)
                }),
            )))
        }),
    );
    reflect
}

/// Standard globals backed by shared intrinsics, so every lookup returns
/// the same constructor.
const EXTRA_GLOBALS: &[&str] = &[
    "Map",
    "Set",
    "WeakMap",
    "WeakSet",
    "Array",
    "Function",
    "eval",
    "Date",
    "Promise",
    "Proxy",
    "BigInt",
    "DataView",
    "TextDecoder",
    "WeakRef",
    "FinalizationRegistry",
];

fn extra_value(name: &str) -> Option<Value> {
    if let Some(collection) = super::collections::constructor(name) {
        return Some(Value::Function(collection));
    }
    Some(Value::Function(match name {
        "Array" => super::array_methods::array_constructor(),
        "Function" => super::function_builtins::function_constructor(),
        "eval" => super::function_builtins::eval_function(),
        "Date" => super::date::date_constructor(),
        "Promise" => super::promise::promise_constructor(),
        "Proxy" => super::proxy::proxy_constructor(),
        "BigInt" => super::proxy::bigint_function(),
        "TextDecoder" => text_decoder_constructor(),
        "DataView" => super::data_view::constructor(),
        "WeakRef" => super::weak_refs::weak_ref_constructor(),
        "FinalizationRegistry" => super::weak_refs::finalization_registry_constructor(),
        _ => return None,
    }))
}

/// The `globalThis` of code running without a realm (the bare VM used by
/// [`crate::eval`]): one shared object whose missing properties resolve to
/// the standard globals, so `globalThis.Array === Array` holds.
///
/// Limitation: properties written to it are shared by every realm-less
/// evaluation in the process, and top-level `var` declarations of such code
/// do not appear on it.
fn standalone_global_this() -> Object {
    static GLOBAL: OnceLock<Object> = OnceLock::new();
    GLOBAL
        .get_or_init(|| {
            let global = Object::new();
            global.set_property_hooks(
                Arc::new(|name| {
                    Ok(if name == "globalThis" {
                        Some(Value::Object(standalone_global_this()))
                    } else {
                        value(name)
                    })
                }),
                Arc::new(|_, _| Ok(false)),
                Arc::new(|| Ok(Vec::new())),
            );
            global
        })
        .clone()
}

/// Returns a fresh standalone value for a standard global. The VM uses this
/// for its intentionally short-lived, non-persistent global environment.
pub(crate) fn value(name: &str) -> Option<Value> {
    if let Some(value) = extra_value(name) {
        return Some(value);
    }
    if let Some(value) = super::core::value(name) {
        return Some(value);
    }
    match name {
        "RegExp" => Some(Value::Function(super::regexp::constructor())),
        "String" => Some(Value::Function(
            super::primitives::string_constructor_value(),
        )),
        "Number" => Some(Value::Function(
            super::primitives::number_constructor_value(),
        )),
        "Symbol" => Some(Value::Function(symbol_constructor())),
        "ArrayBuffer" => Some(Value::Function(array_buffer_constructor())),
        "Uint8Array" => Some(Value::Function(uint8_array_constructor())),
        "Int8Array" => Some(Value::Function(typed_array_constructor("Int8Array"))),
        "Uint16Array" => Some(Value::Function(typed_array_constructor("Uint16Array"))),
        "Uint32Array" => Some(Value::Function(typed_array_constructor("Uint32Array"))),
        "Uint8ClampedArray" => Some(Value::Function(typed_array_constructor(
            "Uint8ClampedArray",
        ))),
        "TextEncoder" => Some(Value::Function(text_encoder_constructor())),
        "Reflect" => Some(Value::Object(reflect_namespace())),
        "globalThis" => Some(Value::Object(standalone_global_this())),
        _ => super::global_functions::value(name).or_else(|| super::errors::value(name)),
    }
}

/// The prototype shared by every typed array. It inherits from
/// `Array.prototype`, so the generic array methods (`slice`, `indexOf`,
/// `forEach`, ...) work on typed arrays.
///
/// `set(source, offset)` copies an array, typed array, or other array-like
/// into the receiver starting at `offset`, converting each value as an
/// element write does; it throws a `RangeError` when the source does not
/// fit.
///
/// Limitation: all typed-array kinds share this one prototype, so
/// `new Int8Array(1) instanceof Uint8Array` holds, and methods such as
/// `slice` return plain arrays rather than typed arrays. `subarray` is not
/// implemented because typed arrays do not share an underlying buffer.
fn typed_array_prototype() -> Object {
    static PROTOTYPE: OnceLock<Object> = OnceLock::new();
    PROTOTYPE
        .get_or_init(|| {
            let prototype = Object::with_prototype(Some(super::intrinsics::array_prototype()));
            prototype.set_method("set", Arc::new(typed_array_set));
            prototype.set_enumerable("set", false);
            prototype
        })
        .clone()
}

/// `TypedArray.prototype.set(source, offset = 0)`.
fn typed_array_set(args: &[Value]) -> JsResult<Value> {
    let target = super::host_this();
    let Value::Object(object) = &target else {
        return Err(super::intrinsics::type_error(
            "TypedArray.prototype.set called on a non-typed-array",
        ));
    };
    let length = match object.get("length") {
        Some(Value::Number(length)) => length as usize,
        _ => 0,
    };
    let offset = match args.get(1) {
        None | Some(Value::Undefined) => 0.0,
        Some(value) => super::conversions::to_number(value).trunc(),
    };
    if offset.is_nan() || offset < 0.0 {
        return Err(super::intrinsics::range_error("offset is out of bounds"));
    }
    let offset = offset as usize;
    let source = match args.first() {
        Some(source @ (Value::Array(_) | Value::Object(_))) => {
            super::array_methods::elements(source)?
        }
        _ => Vec::new(),
    };
    if offset.saturating_add(source.len()) > length {
        return Err(super::intrinsics::range_error("offset is out of bounds"));
    }
    for (index, value) in source.into_iter().enumerate() {
        let number = Value::Number(super::conversions::to_number(&value));
        object.set_property((offset + index).to_string(), number)?;
    }
    Ok(Value::Undefined)
}

/// The values of an array-like constructor argument (an array, typed
/// array, or object with a `length`), or `None` for other arguments.
fn array_like_source(argument: Option<&Value>) -> JsResult<Option<Vec<Value>>> {
    match argument {
        Some(source @ Value::Array(_)) => super::array_methods::elements(source).map(Some),
        Some(source @ Value::Object(object)) if object.get("length").is_some() => {
            super::array_methods::elements(source).map(Some)
        }
        _ => Ok(None),
    }
}

fn typed_array_constructor(name: &'static str) -> Function {
    let function = Function::from_host_constructor(
        name,
        Arc::new(move |_| Err(JsError::new(format!("Constructor {name} requires 'new'")))),
        Arc::new(move |args| {
            let source = array_like_source(args.first())?;
            let count = match (&source, args.first()) {
                (Some(values), _) => values.len(),
                (None, Some(Value::Number(n))) => checked_length(*n)?,
                _ => 0,
            };
            let bytes_per_element = match name {
                "Uint16Array" => 2,
                "Uint32Array" => 4,
                _ => 1,
            };
            let data = Arc::new(Mutex::new(vec![0.0; count]));
            if let Some(values) = &source {
                let mut target = data.lock().unwrap();
                for (slot, value) in target.iter_mut().zip(values) {
                    *slot = convert_typed(name, numeric_value(value));
                }
            }
            let object = Object::with_prototype(Some(typed_array_prototype()));
            object.set_read_only("length", Value::Number(count as f64));
            object.set_read_only(
                "byteLength",
                Value::Number((count * bytes_per_element) as f64),
            );
            let read = data.clone();
            let write = data.clone();
            object.set_property_hooks(
                Arc::new(move |key| {
                    key.parse::<usize>()
                        .ok()
                        .and_then(|i| read.lock().ok()?.get(i).copied())
                        .map(|n| Ok(Some(Value::Number(n))))
                        .unwrap_or(Ok(None))
                }),
                Arc::new(move |key, value| {
                    let Ok(i) = key.parse::<usize>() else {
                        return Ok(false);
                    };
                    let mut values = write.lock().unwrap();
                    let Some(slot) = values.get_mut(i) else {
                        return Err(JsError::new("typed-array index out of bounds"));
                    };
                    *slot = convert_typed(name, numeric_value(&value));
                    Ok(true)
                }),
                Arc::new(move || Ok((0..count).map(|i| i.to_string()).collect())),
            );
            Ok(Value::Object(object))
        }),
    );
    function.set_own("prototype", Value::Object(typed_array_prototype()));
    function
}

fn numeric_value(value: &Value) -> f64 {
    match value {
        Value::Number(n) => *n,
        Value::Boolean(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::Null => 0.0,
        _ => 0.0,
    }
}

fn convert_typed(name: &str, number: f64) -> f64 {
    if !number.is_finite() {
        return 0.0;
    }
    match name {
        "Int8Array" => (number as i64 as i8) as f64,
        "Uint16Array" => number.rem_euclid(65536.0).trunc(),
        "Uint32Array" => number.rem_euclid(4294967296.0).trunc(),
        "Uint8ClampedArray" => number.round_ties_even().clamp(0.0, 255.0),
        _ => number.rem_euclid(256.0).trunc(),
    }
}

fn text_encoder_constructor() -> Function {
    Function::from_host_constructor(
        "TextEncoder",
        Arc::new(|_| Err(JsError::new("Constructor TextEncoder requires 'new'"))),
        Arc::new(|_| {
            let object = Object::new();
            object.set_read_only("encoding", Value::String("utf-8".into()));
            object.set_method(
                "encode",
                Arc::new(|args| {
                    let text = match args.first() {
                        Some(Value::String(s)) => s.clone(),
                        None | Some(Value::Undefined) => String::new(),
                        Some(v) => format!("{v:?}"),
                    };
                    let source = Object::new();
                    source.set_property("length", Value::Number(text.len() as f64))?;
                    for (index, byte) in text.as_bytes().iter().enumerate() {
                        source.set_property(index.to_string(), Value::Number(f64::from(*byte)))?;
                    }
                    uint8_array_constructor().construct(&[Value::Array(source)])
                }),
            );
            Ok(Value::Object(object))
        }),
    )
}

/// The shared `TextDecoder` constructor. Only UTF-8 is supported; invalid
/// sequences decode to U+FFFD (the `fatal` option is ignored). `decode`
/// accepts typed arrays and other array-likes of byte values; an
/// `ArrayBuffer` decodes as empty because its bytes are not readable.
fn text_decoder_constructor() -> Function {
    static CONSTRUCTOR: OnceLock<Function> = OnceLock::new();
    CONSTRUCTOR
        .get_or_init(|| {
            Function::from_host_constructor(
                "TextDecoder",
                Arc::new(|_| Err(JsError::new("Constructor TextDecoder requires 'new'"))),
                Arc::new(|args| {
                    let label = match args.first() {
                        None | Some(Value::Undefined) => "utf-8".to_owned(),
                        Some(value) => super::conversions::to_js_string(value)
                            .trim()
                            .to_ascii_lowercase(),
                    };
                    if !matches!(label.as_str(), "utf-8" | "utf8" | "unicode-1-1-utf-8") {
                        return Err(super::intrinsics::range_error(&format!(
                            "The encoding label provided ('{label}') is invalid."
                        )));
                    }
                    let object = Object::new();
                    object.set_read_only("encoding", Value::String("utf-8".into()));
                    object.set_read_only("fatal", Value::Boolean(false));
                    object.set_read_only("ignoreBOM", Value::Boolean(false));
                    object.set_method(
                        "decode",
                        Arc::new(|args| {
                            let bytes: Vec<u8> = match args.first() {
                                None | Some(Value::Undefined) => Vec::new(),
                                Some(source) => super::array_methods::elements(source)?
                                    .iter()
                                    .map(|value| super::conversions::to_number(value) as u8)
                                    .collect(),
                            };
                            let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
                            Ok(Value::String(String::from_utf8_lossy(bytes).into_owned()))
                        }),
                    );
                    Ok(Value::Object(object))
                }),
            )
        })
        .clone()
}

fn array_buffer_constructor() -> Function {
    static CONSTRUCTOR: OnceLock<Function> = OnceLock::new();
    CONSTRUCTOR
        .get_or_init(|| {
            let constructor = Function::from_host_constructor(
                "ArrayBuffer",
                Arc::new(|_| Err(JsError::new("Constructor ArrayBuffer requires 'new'"))),
                Arc::new(|args| {
                    let length = byte_length(args.first().unwrap_or(&Value::Number(0.0)))?;
                    Ok(Value::Object(Object::from_array_buffer_bytes(vec![
                        0;
                        length
                    ])))
                }),
            );
            let prototype = array_buffer_prototype();
            prototype.set_constructor(&constructor);
            constructor.set_own_property("prototype", Value::Object(prototype));
            constructor.set_own(
                "isView",
                Value::Function(Function::from_host(
                    "isView",
                    Arc::new(is_array_buffer_view),
                )),
            );
            constructor
        })
        .clone()
}

pub(super) fn array_buffer_prototype() -> Object {
    static PROTOTYPE: OnceLock<Object> = OnceLock::new();
    PROTOTYPE
        .get_or_init(|| {
            let prototype = Object::new();
            prototype.set_method(
                "slice",
                Arc::new(move |args| {
                    let Value::Object(buffer) = super::host_this() else {
                        return Err(JsError::new("TypeError: ArrayBuffer receiver required"));
                    };
                    let Some(bytes) = buffer.array_buffer_bytes() else {
                        return Err(JsError::new("TypeError: ArrayBuffer receiver required"));
                    };
                    let source = bytes.lock().unwrap();
                    let start = index_argument(args.first(), 0, source.len());
                    let end = index_argument(args.get(1), source.len(), source.len());
                    Ok(Value::Object(Object::from_array_buffer_bytes(
                        source[start..end.max(start)].to_vec(),
                    )))
                }),
            );
            prototype
        })
        .clone()
}

/// `ArrayBuffer.isView(value)`: true for `DataView`s and typed arrays.
fn is_array_buffer_view(args: &[Value]) -> JsResult<Value> {
    let Some(Value::Object(object)) = args.first() else {
        return Ok(Value::Boolean(false));
    };
    Ok(Value::Boolean(
        super::data_view::is_data_view(object)
            || object.is_uint8_view()
            || object
                .prototype()
                .is_some_and(|prototype| prototype == typed_array_prototype()),
    ))
}

fn uint8_array_constructor() -> Function {
    let function = Function::from_host_constructor(
        "Uint8Array",
        Arc::new(|_| Err(JsError::new("Constructor Uint8Array requires 'new'"))),
        Arc::new(|args| {
            let (buffer, offset, length) = match args.first() {
                Some(Value::Object(buffer)) if buffer.array_buffer_bytes().is_some() => {
                    let bytes = buffer
                        .array_buffer_bytes()
                        .expect("checked the buffer brand");
                    let available = bytes.lock().unwrap().len();
                    let offset = view_index(args.get(1), available)?;
                    let remaining = available - offset;
                    let length = match args.get(2) {
                        None | Some(Value::Undefined) => remaining,
                        value => view_index(value, remaining)?,
                    };
                    (buffer.clone(), offset, length)
                }
                _ => {
                    let source = array_like_source(args.first())?;
                    let length = match (&source, args.first()) {
                        (Some(values), _) => values.len(),
                        (None, Some(Value::Number(number))) => checked_length(*number)?,
                        _ => 0,
                    };
                    let mut bytes = vec![0; length];
                    if let Some(values) = source {
                        for (byte, value) in bytes.iter_mut().zip(values) {
                            *byte = to_byte(super::conversions::to_number(&value));
                        }
                    }
                    (Object::from_array_buffer_bytes(bytes), 0, length)
                }
            };
            let object = Object::from_uint8_view(
                typed_array_prototype(),
                buffer.clone(),
                offset..offset + length,
            );
            object.set_read_only("length", Value::Number(length as f64));
            object.set_read_only("byteLength", Value::Number(length as f64));
            object.set_read_only("byteOffset", Value::Number(offset as f64));
            object.set_read_only("buffer", Value::Object(buffer.clone()));
            let bytes = buffer
                .array_buffer_bytes()
                .expect("typed array has a backing buffer");
            let read = bytes.clone();
            let write = bytes.clone();
            object.set_property_hooks(
                Arc::new(move |key| {
                    let Ok(index) = key.parse::<usize>() else {
                        return Ok(None);
                    };
                    Ok((index < length)
                        .then(|| Value::Number(f64::from(read.lock().unwrap()[offset + index]))))
                }),
                Arc::new(move |key, value| {
                    let Ok(index) = key.parse::<usize>() else {
                        return Ok(false);
                    };
                    let mut bytes = write.lock().unwrap();
                    if index >= length {
                        return Err(JsError::new("typed-array index out of bounds"));
                    }
                    let Value::Number(number) = value else {
                        return Err(JsError::new("typed-array value is not a number"));
                    };
                    bytes[offset + index] = to_byte(number);
                    Ok(true)
                }),
                Arc::new(move || Ok((0..length).map(|index| index.to_string()).collect())),
            );
            Ok(Value::Object(object))
        }),
    );
    function.set_own("prototype", Value::Object(typed_array_prototype()));
    function
}

fn view_index(value: Option<&Value>, maximum: usize) -> JsResult<usize> {
    let index = value.map_or(0.0, super::conversions::to_number).trunc();
    if index < 0.0 || index > maximum as f64 {
        return Err(super::intrinsics::range_error(
            "typed-array view exceeds the ArrayBuffer bounds",
        ));
    }
    Ok(index as usize)
}

fn checked_length(number: f64) -> JsResult<usize> {
    if !number.is_finite() || number < 0.0 || number.fract() != 0.0 || number > usize::MAX as f64 {
        return Err(JsError::new("invalid typed-array length"));
    }
    Ok(number as usize)
}

fn to_byte(number: f64) -> u8 {
    if !number.is_finite() {
        return 0;
    }
    (number.rem_euclid(256.0)) as u8
}

fn byte_length(value: &Value) -> JsResult<usize> {
    match value {
        Value::Number(number) => checked_length(*number),
        _ => Err(JsError::new("invalid ArrayBuffer length")),
    }
}

fn index_argument(value: Option<&Value>, default: usize, length: usize) -> usize {
    let Some(value) = value.filter(|value| !matches!(value, Value::Undefined)) else {
        return default;
    };
    let offset = super::conversions::to_number(value).trunc();
    if offset < 0.0 {
        length.saturating_sub((-offset) as usize)
    } else {
        (offset as usize).min(length)
    }
}

/// Well-known symbols that act as property keys, by name after `Symbol.`.
/// [`super::conversions::to_property_key`] turns each into the key `@@name`.
pub(crate) const KEYED_WELL_KNOWN_SYMBOLS: [&str; 12] = [
    "iterator",
    "match",
    "matchAll",
    "replace",
    "search",
    "split",
    "asyncIterator",
    "toStringTag",
    "hasInstance",
    "species",
    "unscopables",
    "isConcatSpreadable",
];

// Well-known symbols share identity across constructors and realms.
// Limitation: like Symbol(), symbols are object handles rather than a distinct
// primitive variant. The iterator and regular-expression keys are supported
// by property access; automatic resource disposal is not modeled.
fn symbol_constructor() -> Function {
    static KEYED: OnceLock<Vec<(&'static str, Object)>> = OnceLock::new();
    static DISPOSE: OnceLock<Object> = OnceLock::new();
    static TO_PRIMITIVE: OnceLock<Object> = OnceLock::new();
    static ASYNC_DISPOSE: OnceLock<Object> = OnceLock::new();
    static ITERATOR: OnceLock<Object> = OnceLock::new();
    let function = Function::from_host(
        "Symbol",
        Arc::new(|args| {
            let description = match args.first() {
                None | Some(Value::Undefined) => None,
                Some(value) => Some(super::conversions::to_js_string(value)),
            };
            Ok(Value::Object(new_symbol(description)))
        }),
    );
    function.set_own(
        "for",
        Value::Function(Function::from_host(
            "for",
            Arc::new(|args| {
                let key =
                    super::conversions::to_js_string(args.first().unwrap_or(&Value::Undefined));
                let mut registry = symbol_registry()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some((_, symbol)) = registry.iter().find(|(name, _)| *name == key) {
                    return Ok(Value::Object(symbol.clone()));
                }
                let symbol = new_symbol(Some(key.clone()));
                registry.push((key, symbol.clone()));
                Ok(Value::Object(symbol))
            }),
        )),
    );
    function.set_own(
        "keyFor",
        Value::Function(Function::from_host(
            "keyFor",
            Arc::new(|args| {
                let Some(Value::Object(symbol)) = args.first() else {
                    return Err(super::intrinsics::type_error("Symbol.keyFor: not a symbol"));
                };
                let registry = symbol_registry()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                Ok(registry
                    .iter()
                    .find(|(_, registered)| registered == symbol)
                    .map(|(key, _)| Value::String(key.clone()))
                    .unwrap_or(Value::Undefined))
            }),
        )),
    );
    let dispose = DISPOSE.get_or_init(|| {
        let symbol = Object::new();
        symbol.set_read_only("description", Value::String("Symbol.dispose".into()));
        symbol
    });
    let to_primitive = TO_PRIMITIVE.get_or_init(|| {
        let symbol = Object::new();
        symbol.set_read_only("description", Value::String("Symbol.toPrimitive".into()));
        symbol
    });
    let async_dispose = ASYNC_DISPOSE.get_or_init(|| {
        let symbol = Object::new();
        symbol.set_read_only("description", Value::String("Symbol.asyncDispose".into()));
        symbol
    });
    let iterator = ITERATOR.get_or_init(|| {
        let symbol = Object::new();
        symbol.set_read_only("description", Value::String("Symbol.iterator".into()));
        symbol
    });
    match &*function.0 {
        super::FunctionKind::Host { properties, .. } => {
            properties.set_read_only("dispose", Value::Object(dispose.clone()));
            properties.set_read_only("toPrimitive", Value::Object(to_primitive.clone()));
            properties.set_read_only("asyncDispose", Value::Object(async_dispose.clone()));
            properties.set_read_only("iterator", Value::Object(iterator.clone()));
            let keyed = KEYED.get_or_init(|| {
                KEYED_WELL_KNOWN_SYMBOLS[1..]
                    .iter()
                    .map(|name| {
                        let symbol = Object::new();
                        symbol
                            .set_read_only("description", Value::String(format!("Symbol.{name}")));
                        (*name, symbol)
                    })
                    .collect()
            });
            for (name, symbol) in keyed {
                properties.set_read_only(*name, Value::Object(symbol.clone()));
            }
            properties.set_read_only("prototype", Value::Object(symbol_prototype()));
        }
        _ => unreachable!(),
    }
    function
}

/// The process-wide `Symbol.for` registry, in registration order.
fn symbol_registry() -> &'static Mutex<Vec<(String, Object)>> {
    static REGISTRY: OnceLock<Mutex<Vec<(String, Object)>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(Vec::new()))
}

/// The shared `Symbol.prototype`, with `toString` and `valueOf`.
fn symbol_prototype() -> Object {
    static PROTOTYPE: OnceLock<Object> = OnceLock::new();
    PROTOTYPE
        .get_or_init(|| {
            let prototype = Object::new();
            prototype.set_method(
                "toString",
                Arc::new(|_| {
                    let this = super::host_this();
                    let description = match &this {
                        Value::Object(symbol) => match symbol.get_own("description") {
                            Some(Value::String(text)) => text,
                            _ => String::new(),
                        },
                        _ => String::new(),
                    };
                    Ok(Value::String(format!("Symbol({description})")))
                }),
            );
            prototype.set_method("valueOf", Arc::new(|_| Ok(super::host_this())));
            prototype.set_enumerable("toString", false);
            prototype.set_enumerable("valueOf", false);
            prototype
        })
        .clone()
}

/// The hidden own property holding a symbol's unique property key.
pub(crate) const SYMBOL_KEY: &str = "[[SymbolKey]]";

/// Creates a new unique symbol. Symbols are objects whose hidden
/// [`SYMBOL_KEY`] property gives each one a distinct property key, so
/// `object[Symbol('a')]` and `object[Symbol('a')]` name different
/// properties.
fn new_symbol(description: Option<String>) -> Object {
    static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let symbol = Object::with_prototype(Some(symbol_prototype()));
    let key = format!("@@symbol:{id}:{}", description.as_deref().unwrap_or(""));
    symbol.set_read_only(SYMBOL_KEY, Value::String(key));
    symbol.set_enumerable(SYMBOL_KEY, false);
    symbol.set_read_only(
        "description",
        description.map(Value::String).unwrap_or(Value::Undefined),
    );
    symbol.set_enumerable("description", false);
    symbol
}

fn object_argument(args: &[Value], index: usize) -> JsResult<Object> {
    match args.get(index) {
        Some(Value::Object(object) | Value::Array(object)) => Ok(object.clone()),
        _ => Err(JsError::new("Reflect target is not an object")),
    }
}

fn property_key(value: &Value) -> String {
    value.to_string()
}
