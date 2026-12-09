//! `DataView`: byte-addressed reads and writes over an `ArrayBuffer`.
//!
//! The view shares the buffer's storage, so a `Uint8Array` over the same
//! buffer observes every write and vice versa.
//!
//! Limitations: the engine has no BigInt primitive, so `getBigInt64` /
//! `getBigUint64` return Numbers (exact only up to 2^53) and `setBigInt64` /
//! `setBigUint64` accept Numbers. `buffer`, `byteLength` and `byteOffset`
//! are read-only own data properties of each view rather than prototype
//! accessors. Buffers are fixed-length, so views never go out of bounds
//! after construction. `SharedArrayBuffer` does not exist in this engine.

use std::sync::{Arc, Mutex, OnceLock};

use super::conversions::{is_truthy, to_number};
use super::intrinsics::{range_error, type_error};
use crate::{Function, JsResult, Object, Value};

/// Native state attached to every `DataView` instance.
struct DataViewState {
    /// Shared storage of the viewed `ArrayBuffer`.
    bytes: Arc<Mutex<Vec<u8>>>,
    /// First viewed byte, in bytes from the start of the buffer.
    offset: usize,
    /// Number of viewed bytes.
    length: usize,
}

/// Element kinds readable and writable through a `DataView`.
#[derive(Clone, Copy)]
enum Kind {
    Int8,
    Uint8,
    Int16,
    Uint16,
    Int32,
    Uint32,
    Float32,
    Float64,
    BigInt64,
    BigUint64,
}

/// Method-name suffix, element kind, and size in bytes.
const KINDS: [(&str, Kind, usize); 10] = [
    ("Int8", Kind::Int8, 1),
    ("Uint8", Kind::Uint8, 1),
    ("Int16", Kind::Int16, 2),
    ("Uint16", Kind::Uint16, 2),
    ("Int32", Kind::Int32, 4),
    ("Uint32", Kind::Uint32, 4),
    ("Float32", Kind::Float32, 4),
    ("Float64", Kind::Float64, 8),
    ("BigInt64", Kind::BigInt64, 8),
    ("BigUint64", Kind::BigUint64, 8),
];

impl Kind {
    /// Decodes the little-endian value held in the low bytes of `raw`.
    fn decode(self, raw: u64) -> f64 {
        match self {
            Kind::Int8 => f64::from(raw as u8 as i8),
            Kind::Uint8 => f64::from(raw as u8),
            Kind::Int16 => f64::from(raw as u16 as i16),
            Kind::Uint16 => f64::from(raw as u16),
            Kind::Int32 => f64::from(raw as u32 as i32),
            Kind::Uint32 => f64::from(raw as u32),
            Kind::Float32 => f64::from(f32::from_bits(raw as u32)),
            Kind::Float64 => f64::from_bits(raw),
            Kind::BigInt64 => raw as i64 as f64,
            Kind::BigUint64 => raw as f64,
        }
    }

    /// Encodes a Number as the little-endian bits of this element type.
    fn encode(self, value: f64) -> u64 {
        match self {
            Kind::Float32 => u64::from((value as f32).to_bits()),
            Kind::Float64 => value.to_bits(),
            _ if !value.is_finite() => 0,
            Kind::BigInt64 | Kind::BigUint64 => {
                if value < 0.0 {
                    (value.trunc() as i64) as u64
                } else {
                    value.trunc() as u64
                }
            }
            _ => value.trunc().rem_euclid(4_294_967_296.0) as u64,
        }
    }
}

fn to_index(value: Option<&Value>, what: &str) -> JsResult<usize> {
    let number = match value {
        None | Some(Value::Undefined) => 0.0,
        Some(value) => to_number(value),
    };
    let number = if number.is_nan() { 0.0 } else { number.trunc() };
    if !(0.0..=9_007_199_254_740_991.0).contains(&number) {
        return Err(range_error(&format!("Invalid DataView {what}")));
    }
    Ok(number as usize)
}

/// True when `object` is a `DataView` instance.
pub(super) fn is_data_view(object: &Object) -> bool {
    object.internal::<DataViewState>().is_some()
}

fn state_of(this: &Value) -> JsResult<Arc<DataViewState>> {
    match this {
        Value::Object(object) => object.internal::<DataViewState>(),
        _ => None,
    }
    .ok_or_else(|| type_error("Receiver is not a DataView"))
}

/// Shared body of every `getX` / `setX` method.
fn access(args: &[Value], kind: Kind, size: usize, write: bool) -> JsResult<Value> {
    let state = state_of(&super::host_this())?;
    let index = to_index(args.first(), "offset")?;
    let value = if write {
        to_number(args.get(1).unwrap_or(&Value::Undefined))
    } else {
        0.0
    };
    let flag = args.get(if write { 2 } else { 1 });
    let little = flag.is_some_and(is_truthy);
    if index.checked_add(size).is_none_or(|end| end > state.length) {
        return Err(range_error("Offset is outside the bounds of the DataView"));
    }
    let start = state.offset + index;
    let mut bytes = state.bytes.lock().unwrap_or_else(|e| e.into_inner());
    let slice = &mut bytes[start..start + size];
    if write {
        let le = kind.encode(value).to_le_bytes();
        for (position, target) in slice.iter_mut().enumerate() {
            *target = if little {
                le[position]
            } else {
                le[size - 1 - position]
            };
        }
        Ok(Value::Undefined)
    } else {
        let mut le = [0_u8; 8];
        for (position, byte) in slice.iter().enumerate() {
            let slot = if little {
                position
            } else {
                size - 1 - position
            };
            le[slot] = *byte;
        }
        Ok(Value::Number(kind.decode(u64::from_le_bytes(le))))
    }
}

fn prototype() -> Object {
    static PROTOTYPE: OnceLock<Object> = OnceLock::new();
    PROTOTYPE
        .get_or_init(|| {
            let prototype = Object::new();
            for (name, kind, size) in KINDS {
                for write in [false, true] {
                    let method = format!("{}{name}", if write { "set" } else { "get" });
                    prototype.set_method(
                        method.clone(),
                        Arc::new(move |args| access(args, kind, size, write)),
                    );
                    prototype.set_enumerable(&method, false);
                }
            }
            prototype
        })
        .clone()
}

/// The shared `DataView` constructor:
/// `new DataView(buffer, byteOffset = 0, byteLength = buffer.byteLength - byteOffset)`.
///
/// Throws `TypeError` unless `buffer` is an `ArrayBuffer` and `RangeError`
/// when the requested window exceeds the buffer.
pub(super) fn constructor() -> Function {
    static CONSTRUCTOR: OnceLock<Function> = OnceLock::new();
    CONSTRUCTOR
        .get_or_init(|| {
            let constructor = Function::from_host_constructor(
                "DataView",
                Arc::new(|_| Err(type_error("Constructor DataView requires 'new'"))),
                Arc::new(|args| {
                    let Some(Value::Object(buffer)) = args.first() else {
                        return Err(type_error(
                            "First argument to DataView constructor must be an ArrayBuffer",
                        ));
                    };
                    let Some(bytes) = buffer.array_buffer_bytes().cloned() else {
                        return Err(type_error(
                            "First argument to DataView constructor must be an ArrayBuffer",
                        ));
                    };
                    let available = bytes.lock().unwrap_or_else(|e| e.into_inner()).len();
                    let offset = to_index(args.get(1), "offset")?;
                    if offset > available {
                        return Err(range_error(&format!(
                            "Start offset {offset} is outside the bounds of the buffer"
                        )));
                    }
                    let length = match args.get(2) {
                        None | Some(Value::Undefined) => available - offset,
                        value => {
                            let length = to_index(value, "length")?;
                            if offset + length > available {
                                return Err(range_error(&format!(
                                    "Invalid DataView length {length}"
                                )));
                            }
                            length
                        }
                    };
                    let object = Object::with_prototype(Some(prototype()));
                    object.set_read_only("buffer", Value::Object(buffer.clone()));
                    object.set_read_only("byteLength", Value::Number(length as f64));
                    object.set_read_only("byteOffset", Value::Number(offset as f64));
                    object.set_internal(Arc::new(DataViewState {
                        bytes,
                        offset,
                        length,
                    }));
                    Ok(Value::Object(object))
                }),
            );
            let prototype = prototype();
            prototype.set_constructor(&constructor);
            constructor.set_own_property("prototype", Value::Object(prototype));
            constructor
        })
        .clone()
}
