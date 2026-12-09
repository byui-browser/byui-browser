//! The File API `Blob` interface.
//!
//! `new Blob(parts, {type})` concatenates its parts: strings as UTF-8,
//! other Blobs by their bytes, and arrays, typed arrays, and other
//! array-likes as one byte per element. A Blob exposes `size` (in bytes),
//! `type` (ASCII-lowercased, or empty when it contains characters outside
//! U+0020..U+007E), `slice(start, end, contentType)` with negative offsets
//! counted from the end, and `text()`, which resolves to the bytes decoded as
//! UTF-8.
//!
//! Limitations: `arrayBuffer()`, `bytes()`, and `stream()` are not
//! implemented; the `endings: "native"` option is ignored; typed arrays
//! wider than one byte per element contribute one byte per element; and an
//! `ArrayBuffer` part contributes `byteLength` zero bytes because this
//! engine's `ArrayBuffer` contents are not readable.

use std::sync::{Arc, Mutex};

use js::{Function, JsError, JsResult, Object, Realm, Value, WeakObject};

/// The bytes behind each live Blob wrapper, so a Blob passed as a part of
/// another Blob contributes its contents.
type BlobEntry = (WeakObject, Arc<Vec<u8>>);
static BLOBS: Mutex<Vec<BlobEntry>> = Mutex::new(Vec::new());

/// The bytes of a Blob wrapper, or `None` when `object` is not a Blob.
pub(crate) fn bytes_of(object: &Object) -> Option<Arc<Vec<u8>>> {
    BLOBS
        .lock()
        .unwrap()
        .iter()
        .find(|(weak, _)| weak.upgrade().as_ref() == Some(object))
        .map(|(_, bytes)| Arc::clone(bytes))
}

/// The bytes one Blob part contributes.
fn part_bytes(part: &Value, output: &mut Vec<u8>) -> JsResult<()> {
    match part {
        Value::Object(object) | Value::Array(object) => {
            if let Some(bytes) = bytes_of(object) {
                output.extend_from_slice(&bytes);
                return Ok(());
            }
            match object.get("length") {
                Some(Value::Number(length)) if length.is_finite() && length >= 0.0 => {
                    for index in 0..length as usize {
                        let number = match object.get(&index.to_string()) {
                            Some(Value::Number(number)) if number.is_finite() => number,
                            _ => 0.0,
                        };
                        output.push(number.rem_euclid(256.0) as u8);
                    }
                }
                _ => match object.get("byteLength") {
                    Some(Value::Number(length)) if length.is_finite() && length >= 0.0 => {
                        output.resize(output.len() + length as usize, 0);
                    }
                    _ => output.extend_from_slice(part.to_string().as_bytes()),
                },
            }
        }
        other => output.extend_from_slice(other.to_string().as_bytes()),
    }
    Ok(())
}

/// The `type` of a Blob: ASCII-lowercased, or empty when it contains a
/// character outside U+0020..U+007E, as the File API requires.
fn normalize_type(value: &str) -> String {
    if value
        .chars()
        .all(|character| (' '..='~').contains(&character))
    {
        value.to_ascii_lowercase()
    } else {
        String::new()
    }
}

/// Resolves a `slice()` offset: negative values count from the end, and
/// the result is clamped to `0..=size`.
fn relative_offset(value: Option<&Value>, size: usize, default: usize) -> usize {
    let number = match value {
        None | Some(Value::Undefined) => return default,
        Some(Value::Number(number)) => *number,
        Some(other) => other.to_string().trim().parse().unwrap_or(0.0),
    };
    if number.is_nan() {
        return 0;
    }
    let size_f = size as f64;
    let offset = if number < 0.0 {
        (size_f + number.trunc()).max(0.0)
    } else {
        number.trunc().min(size_f)
    };
    offset as usize
}

/// Builds a Blob wrapper holding `bytes` with content type `content_type`.
fn blob_object(bytes: Vec<u8>, content_type: String) -> Object {
    let object = Object::with_prototype(Some(crate::interfaces::shared_prototype("Blob")));
    let bytes = Arc::new(bytes);
    object.set_read_only("size", Value::Number(bytes.len() as f64));
    object.set_read_only("type", Value::String(content_type));
    {
        let bytes = Arc::clone(&bytes);
        object.set_method(
            "text",
            Arc::new(move |_| {
                Ok(crate::fetch::fulfilled(Value::String(
                    String::from_utf8_lossy(&bytes).into_owned(),
                )))
            }),
        );
    }
    {
        let bytes = Arc::clone(&bytes);
        object.set_method(
            "slice",
            Arc::new(move |arguments| {
                let size = bytes.len();
                let start = relative_offset(arguments.first(), size, 0);
                let end = relative_offset(arguments.get(1), size, size).max(start);
                let content_type = match arguments.get(2) {
                    None | Some(Value::Undefined) => String::new(),
                    Some(value) => normalize_type(&value.to_string()),
                };
                Ok(Value::Object(blob_object(
                    bytes[start..end].to_vec(),
                    content_type,
                )))
            }),
        );
    }
    let mut entries = BLOBS.lock().unwrap();
    entries.retain(|(weak, _)| weak.upgrade().is_some());
    entries.push((object.downgrade(), bytes));
    object
}

/// Implements `new Blob(blobParts, options)`.
fn construct(arguments: &[Value]) -> JsResult<Value> {
    let mut bytes = Vec::new();
    match arguments.first() {
        None | Some(Value::Undefined) => {}
        Some(Value::Array(parts)) => {
            let length = match parts.get("length") {
                Some(Value::Number(length)) => length as usize,
                _ => 0,
            };
            for index in 0..length {
                let part = parts.get(&index.to_string()).unwrap_or(Value::Undefined);
                part_bytes(&part, &mut bytes)?;
            }
        }
        Some(_) => {
            return Err(JsError::thrown(crate::interfaces::type_error(
                "Failed to construct 'Blob': The provided value cannot be converted to a sequence.",
            )));
        }
    }
    let content_type = match arguments.get(1) {
        Some(Value::Object(options)) => match options.get("type") {
            None | Some(Value::Undefined) => String::new(),
            Some(value) => normalize_type(&value.to_string()),
        },
        _ => String::new(),
    };
    Ok(Value::Object(blob_object(bytes, content_type)))
}

/// Registers the `Blob` constructor as a global and a `window` property.
pub(crate) fn register(realm: &mut Realm) -> JsResult<()> {
    let constructor = Function::from_host_constructor(
        "Blob",
        Arc::new(|_| Err(JsError::runtime("Blob constructor requires 'new'"))),
        Arc::new(construct),
    );
    let prototype = crate::interfaces::shared_prototype("Blob");
    crate::interfaces::attach(&constructor, &prototype);
    crate::interfaces::expose(realm, "Blob", Value::Function(constructor))
}
