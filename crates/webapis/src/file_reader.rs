//! The File API `FileReader` interface.
//!
//! A `FileReader` reads a `Blob` or `File` with `readAsText(blob, encoding)`,
//! `readAsDataURL`, `readAsArrayBuffer`, or `readAsBinaryString`. The read is
//! asynchronous: the call sets `readyState` to `LOADING` (1) and queues a
//! `setTimeout(..., 0)` task, so `loadstart`, `progress`, `load`, and
//! `loadend` fire (to `on*` handlers and `addEventListener` listeners) when
//! the browser next runs timers, after the calling script has finished. On
//! completion `readyState` is `DONE` (2) and `result` holds the data.
//! `abort()` during a read cancels it and fires `abort` and `loadend`.
//! Without a `setTimeout` global the read completes during the call.
//!
//! Limitations:
//! - Blob bytes are already in memory, so a single `progress` event fires with
//!   `loaded === total`; there is no incremental reading.
//! - `error` is never produced for in-memory Blobs; the `error` property stays
//!   `null`.
//! - `readAsText` decodes with any label known to `encoding_rs`, falling back
//!   to UTF-8 for an unknown label, and honours a leading byte-order mark.

use std::sync::{Arc, Mutex};

use js::{Function, JsError, JsResult, Object, Realm, ScriptEvaluator, Value, WeakObject};

use crate::event::{EventTarget, EventTargetRef, dispatch_event_target, event_object};
use crate::event_handler::{HandlerContext, define_handlers};

/// Event handler names exposed by `FileReader`.
const HANDLERS: &[&str] = &["loadstart", "progress", "load", "abort", "error", "loadend"];

/// How a read presents the Blob's bytes in `result`.
#[derive(Clone, Copy)]
enum Format {
    Text,
    DataUrl,
    ArrayBuffer,
    BinaryString,
}

/// Mutable state behind one `FileReader`.
#[derive(Default)]
struct ReaderState {
    /// Incremented by each read and `abort()`, so a stale queued task does
    /// nothing.
    generation: u64,
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let value = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        output.push(ALPHABET[(value >> 18) as usize & 63] as char);
        output.push(ALPHABET[(value >> 12) as usize & 63] as char);
        output.push(if chunk.len() > 1 {
            ALPHABET[(value >> 6) as usize & 63] as char
        } else {
            '='
        });
        output.push(if chunk.len() > 2 {
            ALPHABET[value as usize & 63] as char
        } else {
            '='
        });
    }
    output
}

/// Computes the `result` value of a finished read.
fn result_value(format: Format, bytes: &[u8], content_type: &str, label: Option<&str>) -> Value {
    match format {
        Format::Text => {
            let encoding = label
                .and_then(|label| encoding_rs::Encoding::for_label(label.trim().as_bytes()))
                .unwrap_or(encoding_rs::UTF_8);
            Value::String(encoding.decode(bytes).0.into_owned())
        }
        Format::DataUrl => {
            let media = if content_type.is_empty() {
                "application/octet-stream"
            } else {
                content_type
            };
            Value::String(format!("data:{media};base64,{}", base64(bytes)))
        }
        Format::ArrayBuffer => Value::Object(Object::from_array_buffer_bytes(bytes.to_vec())),
        Format::BinaryString => Value::String(bytes.iter().map(|&byte| char::from(byte)).collect()),
    }
}

/// Dispatches a (progress) event at the reader.
fn fire(target: &EventTargetRef, object: &Object, event_type: &str, size: Option<usize>) {
    let event = event_object(event_type.to_owned(), false, false);
    if let Some(size) = size {
        event.set("loaded", Value::Number(size as f64));
        event.set("total", Value::Number(size as f64));
        event.set("lengthComputable", Value::Boolean(true));
    }
    if let Err(error) = dispatch_event_target(target, object, &[Value::Object(event)]) {
        log::warn!("FileReader {event_type} dispatch failed: {error}");
    }
}

fn new_reader(window: WeakObject, evaluator: ScriptEvaluator) -> Object {
    let object = Object::new();
    let state = Arc::new(Mutex::new(ReaderState::default()));
    let target: EventTargetRef = Arc::new(Mutex::new(EventTarget::default()));
    target.lock().unwrap().evaluator = Some(evaluator.clone());
    define_handlers(
        &object,
        &HandlerContext::new(Arc::clone(&target), Some(evaluator)),
        HANDLERS,
    );
    object.set("readyState", Value::Number(0.0));
    object.set("result", Value::Null);
    object.set("error", Value::Null);
    for (name, value) in [("EMPTY", 0.0), ("LOADING", 1.0), ("DONE", 2.0)] {
        object.set(name, Value::Number(value));
        object.set_enumerable(name, false);
    }

    let add_target = Arc::clone(&target);
    object.set_method(
        "addEventListener",
        Arc::new(move |arguments| {
            crate::event::add_event_listener_to_target(&add_target, arguments, "FileReader")
        }),
    );
    let remove_target = Arc::clone(&target);
    object.set_method(
        "removeEventListener",
        Arc::new(move |arguments| {
            crate::event::remove_event_listener_from_target(&remove_target, arguments)
        }),
    );
    let dispatch_target = Arc::clone(&target);
    let dispatch_object = object.downgrade();
    object.set_method(
        "dispatchEvent",
        Arc::new(move |arguments| match dispatch_object.upgrade() {
            Some(object) => dispatch_event_target(&dispatch_target, &object, arguments),
            None => Ok(Value::Boolean(true)),
        }),
    );

    for (method, format) in [
        ("readAsText", Format::Text),
        ("readAsDataURL", Format::DataUrl),
        ("readAsArrayBuffer", Format::ArrayBuffer),
        ("readAsBinaryString", Format::BinaryString),
    ] {
        let state = Arc::clone(&state);
        let target = Arc::clone(&target);
        let weak = object.downgrade();
        let window = window.clone();
        object.set_method(
            method,
            Arc::new(move |arguments| {
                let Some(object) = weak.upgrade() else {
                    return Ok(Value::Undefined);
                };
                let blob = arguments.first().and_then(crate::blob::blob_bytes);
                let Some(bytes) = blob else {
                    return Err(JsError::thrown(crate::interfaces::type_error(&format!(
                        "Failed to execute '{method}' on 'FileReader': parameter 1 is not of type 'Blob'."
                    ))));
                };
                if matches!(object.get("readyState"), Some(Value::Number(n)) if n == 1.0) {
                    return Err(JsError::new(
                        "InvalidStateError: The FileReader is already reading",
                    ));
                }
                let content_type = match arguments.first() {
                    Some(Value::Object(blob)) => {
                        blob.get("type").map(|v| v.to_string()).unwrap_or_default()
                    }
                    _ => String::new(),
                };
                let label = match arguments.get(1) {
                    None | Some(Value::Undefined | Value::Null) => None,
                    Some(value) => Some(value.to_string()),
                };
                let generation = {
                    let mut state = state.lock().unwrap();
                    state.generation += 1;
                    state.generation
                };
                object.set("readyState", Value::Number(1.0));
                object.set("result", Value::Null);
                object.set("error", Value::Null);
                let task_state = Arc::clone(&state);
                let task_target = Arc::clone(&target);
                let task_object = object.downgrade();
                let task = move || {
                    if task_state.lock().unwrap().generation != generation {
                        return;
                    }
                    let Some(object) = task_object.upgrade() else {
                        return;
                    };
                    let size = bytes.len();
                    fire(&task_target, &object, "loadstart", Some(0));
                    if task_state.lock().unwrap().generation != generation {
                        return;
                    }
                    fire(&task_target, &object, "progress", Some(size));
                    if task_state.lock().unwrap().generation != generation {
                        return;
                    }
                    object.set(
                        "result",
                        result_value(format, &bytes, &content_type, label.as_deref()),
                    );
                    object.set("readyState", Value::Number(2.0));
                    fire(&task_target, &object, "load", Some(size));
                    fire(&task_target, &object, "loadend", Some(size));
                };
                let set_timeout = match window.upgrade().and_then(|window| window.get("setTimeout"))
                {
                    Some(Value::Function(function)) => Some(function),
                    _ => None,
                };
                crate::xhr::queue(set_timeout.as_ref(), task)?;
                Ok(Value::Undefined)
            }),
        );
    }

    let abort_state = Arc::clone(&state);
    let abort_target = Arc::clone(&target);
    let abort_object = object.downgrade();
    object.set_method(
        "abort",
        Arc::new(move |_| {
            let Some(object) = abort_object.upgrade() else {
                return Ok(Value::Undefined);
            };
            match object.get("readyState") {
                Some(Value::Number(1.0)) => {
                    abort_state.lock().unwrap().generation += 1;
                    object.set("readyState", Value::Number(2.0));
                    object.set("result", Value::Null);
                    fire(&abort_target, &object, "abort", Some(0));
                    fire(&abort_target, &object, "loadend", Some(0));
                }
                Some(Value::Number(2.0)) => object.set("result", Value::Null),
                _ => {}
            }
            Ok(Value::Undefined)
        }),
    );
    object
}

/// Registers the `FileReader` constructor as a global and a `window` property.
pub(crate) fn register(realm: &mut Realm, window: &Object) -> JsResult<()> {
    let evaluator = realm.script_evaluator();
    let event_target = crate::node::event_target_prototype(realm)?;
    let prototype = Object::with_prototype(Some(event_target));
    let window = window.downgrade();
    let constructor_prototype = prototype.clone();
    let constructor = Function::from_host_constructor(
        "FileReader",
        Arc::new(|_| Err(JsError::runtime("FileReader constructor requires 'new'"))),
        Arc::new(move |_| {
            let reader = new_reader(window.clone(), evaluator.clone());
            crate::interfaces::adopt(&reader, &constructor_prototype);
            Ok(Value::Object(reader))
        }),
    );
    crate::interfaces::attach(&constructor, &prototype);
    crate::interfaces::declare_methods(
        &prototype,
        &[
            "readAsText",
            "readAsDataURL",
            "readAsArrayBuffer",
            "readAsBinaryString",
            "abort",
        ],
    );
    for (name, value) in [("EMPTY", 0.0), ("LOADING", 1.0), ("DONE", 2.0)] {
        constructor.set_own_property(name, Value::Number(value));
        prototype.set_read_only(name, Value::Number(value));
    }
    crate::interfaces::expose(realm, "FileReader", Value::Function(constructor))
}

#[cfg(test)]
mod tests {
    use js::{Realm, Value};

    fn realm() -> (Realm, js::Object) {
        let mut realm = Realm::new();
        let window = crate::register_window_with_url(&mut realm, "https://example.test/").unwrap();
        (realm, window)
    }

    fn run_timers(window: &js::Object) {
        for _ in 0..3 {
            crate::run_window_timers(window).unwrap();
        }
    }

    #[test]
    fn reads_are_asynchronous_and_fire_events_in_order() {
        let (realm, window) = realm();
        assert_eq!(
            realm.evaluate_script(
                "var log = []; var r = new FileReader();\
                 r.onloadstart = function () { log.push('loadstart:' + r.readyState); };\
                 r.addEventListener('progress', function (e) { log.push('progress:' + e.loaded); });\
                 r.onload = function () { log.push('load:' + r.result + ':' + r.readyState); };\
                 r.onloadend = function () { log.push('loadend'); };\
                 r.readAsText(new Blob(['héllo']));\
                 log.push('sync:' + r.readyState + ':' + r.result + ':' + (r instanceof EventTarget) +\
                   ':' + FileReader.DONE + FileReader.LOADING + FileReader.EMPTY); log.length"
            ),
            Ok(Value::Number(1.0))
        );
        run_timers(&window);
        assert_eq!(
            realm.evaluate_script("log.join()"),
            Ok(Value::String(
                "sync:1:null:true:210,loadstart:1,progress:6,load:héllo:2,loadend".into()
            ))
        );
    }

    #[test]
    fn data_url_array_buffer_and_binary_string() {
        let (realm, window) = realm();
        realm
            .evaluate_script(
                "var out = {};\
                 var f = new File(['ab\\u00ff'], 'f.bin', {type: 'text/x-test'});\
                 var a = new FileReader(); a.onload = function () { out.url = a.result; };\
                 a.readAsDataURL(f);\
                 var b = new FileReader(); b.onload = function () { out.len = b.result.byteLength; };\
                 b.readAsArrayBuffer(f);\
                 var c = new FileReader(); c.onload = function () { out.bin = c.result.length; };\
                 c.readAsBinaryString(new Blob([new Uint8Array([200, 1])]));\
                 var d = new FileReader(); d.onload = function () { out.latin = d.result; };\
                 d.readAsText(new Blob([new Uint8Array([233])]), 'iso-8859-1');",
            )
            .unwrap();
        run_timers(&window);
        assert_eq!(
            realm.evaluate_script("[out.url, out.len, out.bin, out.latin].join()"),
            Ok(Value::String(
                "data:text/x-test;base64,YWLDvw==,4,2,é".into()
            ))
        );
    }

    #[test]
    fn abort_cancels_a_pending_read() {
        let (realm, window) = realm();
        realm
            .evaluate_script(
                "var log = []; var r = new FileReader();\
                 r.onload = function () { log.push('load'); };\
                 r.onabort = function () { log.push('abort:' + r.readyState + ':' + r.result); };\
                 r.onloadend = function () { log.push('loadend'); };\
                 r.readAsText(new Blob(['x'])); r.abort();\
                 var threw = false; try { r.readAsText(1); } catch (e) { threw = e instanceof TypeError; }\
                 log.push('threw:' + threw);",
            )
            .unwrap();
        run_timers(&window);
        assert_eq!(
            realm.evaluate_script("log.join()"),
            Ok(Value::String("abort:2:null,loadend,threw:true".into()))
        );
    }
}
