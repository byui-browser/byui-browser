//! The XHR `FormData` interface.
//!
//! `new FormData()` creates an empty entry list; `new FormData(form)` builds
//! it from an `HTMLFormElement` with the same successful-controls algorithm
//! that form submission uses (disabled controls, unchecked checkboxes, and
//! unselected options are skipped). The entry list supports `append`, `set`,
//! `get`, `getAll`, `has`, `delete`, `keys`, `values`, `entries`, `forEach`,
//! and iteration. Values are strings or `File` objects: a `Blob` argument is
//! wrapped in a `File` named by the optional filename (default `"blob"`).
//!
//! A FormData (like a `Blob` or `URLSearchParams`) given as the body of
//! `fetch()`, `Request`, `Response`, or `XMLHttpRequest.send()` is serialized
//! by [`encode_body`]: `multipart/form-data` with a generated boundary for
//! FormData, and the Blob's bytes and type for a Blob. `new
//! URLSearchParams(formData)` copies the entries as strings.
//!
//! Limitations:
//! - `<input type="file">` controls contribute an empty string value, because
//!   this engine has no file picker or selected-file list.
//! - The `FormData(form, submitter)` second argument is ignored.
//! - Snapshots of a `Request` body (`request.clone()`, passing a `Request` to
//!   `fetch()`) round-trip the body through a string, so multipart bodies
//!   containing non-UTF-8 file bytes are altered.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use js::{Function, JsError, JsResult, Object, Realm, Value};

/// One value in a FormData entry list.
#[derive(Clone)]
pub(crate) enum Entry {
    /// A string value.
    Text(String),
    /// A `File` object.
    File(Object),
}

impl Entry {
    fn to_value(&self) -> Value {
        match self {
            Self::Text(text) => Value::String(text.clone()),
            Self::File(file) => Value::Object(file.clone()),
        }
    }

    fn to_text(&self) -> String {
        match self {
            Self::Text(text) => text.clone(),
            Self::File(file) => file
                .get("name")
                .map(|name| name.to_string())
                .unwrap_or_default(),
        }
    }
}

/// The entry list behind one FormData object.
#[derive(Default)]
struct State {
    entries: Mutex<Vec<(String, Entry)>>,
}

fn type_error(message: &str) -> JsError {
    JsError::thrown(crate::interfaces::type_error(message))
}

/// Converts a `Blob` or `File` value to the `File` stored in an entry list,
/// or `None` when the value is not a Blob.
fn to_file(value: &Value, filename: Option<String>) -> Option<Object> {
    let Value::Object(object) = value else {
        return None;
    };
    let bytes = crate::blob::bytes_of(object)?;
    let is_file = matches!(object.get("name"), Some(Value::String(_)))
        && matches!(object.get("lastModified"), Some(Value::Number(_)));
    if is_file && filename.is_none() {
        return Some(object.clone());
    }
    let content_type = object
        .get("type")
        .map(|value| value.to_string())
        .unwrap_or_default();
    let last_modified = match object.get("lastModified") {
        Some(Value::Number(number)) => number,
        _ => now_millis(),
    };
    Some(crate::blob::file_object(
        bytes.to_vec(),
        content_type,
        &filename.unwrap_or_else(|| {
            if is_file {
                object
                    .get("name")
                    .map(|name| name.to_string())
                    .unwrap_or_default()
            } else {
                "blob".to_owned()
            }
        }),
        last_modified,
    ))
}

fn now_millis() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_millis() as f64)
}

/// The entry for `append(name, value, filename)` and `set(...)` arguments.
fn entry_from(arguments: &[Value], method: &str) -> JsResult<(String, Entry)> {
    let [name, value, rest @ ..] = arguments else {
        return Err(type_error(&format!(
            "Failed to execute '{method}' on 'FormData': 2 arguments required."
        )));
    };
    let filename = match rest.first() {
        None | Some(Value::Undefined) => None,
        Some(value) => Some(value.to_string()),
    };
    let entry = match to_file(value, filename.clone()) {
        Some(file) => Entry::File(file),
        None if filename.is_some() => {
            return Err(type_error(&format!(
                "Failed to execute '{method}' on 'FormData': parameter 2 is not of type 'Blob'."
            )));
        }
        None => Entry::Text(value.to_string()),
    };
    Ok((name.to_string(), entry))
}

fn name_argument(arguments: &[Value], method: &str) -> JsResult<String> {
    arguments.first().map(Value::to_string).ok_or_else(|| {
        type_error(&format!(
            "Failed to execute '{method}' on 'FormData': 1 argument required."
        ))
    })
}

/// Creates a FormData object holding `entries`.
pub(crate) fn new_form_data(entries: Vec<(String, Entry)>) -> Object {
    let state = Arc::new(State {
        entries: Mutex::new(entries),
    });
    let object = Object::new();
    object.set_internal(Arc::clone(&state));
    install_methods(&object, &state);
    crate::interfaces::adopt(&object, &crate::interfaces::shared_prototype("FormData"));
    object
}

fn install_methods(object: &Object, state: &Arc<State>) {
    let s = Arc::clone(state);
    object.set_method(
        "append",
        Arc::new(move |arguments| {
            let entry = entry_from(arguments, "append")?;
            s.entries.lock().unwrap().push(entry);
            Ok(Value::Undefined)
        }),
    );
    let s = Arc::clone(state);
    object.set_method(
        "set",
        Arc::new(move |arguments| {
            let (name, entry) = entry_from(arguments, "set")?;
            let mut entries = s.entries.lock().unwrap();
            match entries.iter().position(|(key, _)| *key == name) {
                Some(first) => {
                    entries[first].1 = entry;
                    let mut index = 0;
                    entries.retain(|(key, _)| {
                        index += 1;
                        index - 1 <= first || *key != name
                    });
                }
                None => entries.push((name, entry)),
            }
            Ok(Value::Undefined)
        }),
    );
    let s = Arc::clone(state);
    object.set_method(
        "get",
        Arc::new(move |arguments| {
            let name = name_argument(arguments, "get")?;
            Ok(s.entries
                .lock()
                .unwrap()
                .iter()
                .find(|(key, _)| *key == name)
                .map_or(Value::Null, |(_, entry)| entry.to_value()))
        }),
    );
    let s = Arc::clone(state);
    object.set_method(
        "getAll",
        Arc::new(move |arguments| {
            let name = name_argument(arguments, "getAll")?;
            Ok(crate::interfaces::array(
                s.entries
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(key, _)| *key == name)
                    .map(|(_, entry)| entry.to_value())
                    .collect(),
            ))
        }),
    );
    let s = Arc::clone(state);
    object.set_method(
        "has",
        Arc::new(move |arguments| {
            let name = name_argument(arguments, "has")?;
            Ok(Value::Boolean(
                s.entries
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(key, _)| *key == name),
            ))
        }),
    );
    let s = Arc::clone(state);
    object.set_method(
        "delete",
        Arc::new(move |arguments| {
            let name = name_argument(arguments, "delete")?;
            s.entries.lock().unwrap().retain(|(key, _)| *key != name);
            Ok(Value::Undefined)
        }),
    );
    let s = Arc::clone(state);
    let this = object.downgrade();
    object.set_method(
        "forEach",
        Arc::new(move |arguments| {
            let Some(Value::Function(callback)) = arguments.first() else {
                return Err(type_error(
                    "Failed to execute 'forEach' on 'FormData': parameter 1 is not of type 'Function'.",
                ));
            };
            let this_arg = arguments.get(1).cloned().unwrap_or(Value::Undefined);
            let entries = s.entries.lock().unwrap().clone();
            for (name, entry) in entries {
                callback.call_with_this(
                    this_arg.clone(),
                    &[
                        entry.to_value(),
                        Value::String(name),
                        this.upgrade().map_or(Value::Undefined, Value::Object),
                    ],
                )?;
            }
            Ok(Value::Undefined)
        }),
    );
    for (name, kind) in [("entries", 0_u8), ("keys", 1), ("values", 2)] {
        let s = Arc::clone(state);
        let method: js::HostFunction = Arc::new(move |_| {
            let entries = s.entries.lock().unwrap().clone();
            Ok(crate::headers::iterator(
                entries
                    .iter()
                    .map(|(name, entry)| match kind {
                        0 => crate::interfaces::array(vec![
                            Value::String(name.clone()),
                            entry.to_value(),
                        ]),
                        1 => Value::String(name.clone()),
                        _ => entry.to_value(),
                    })
                    .collect(),
            ))
        });
        object.set_method(name, Arc::clone(&method));
        if name == "entries" {
            object.set_method("@@iterator", method);
        }
    }
}

/// Implements `new FormData(form)`.
fn construct(arguments: &[Value]) -> JsResult<Value> {
    let entries = match arguments.first() {
        None | Some(Value::Undefined) => Vec::new(),
        Some(value) => {
            let form = crate::element::form_submission::form_entries(value).ok_or_else(|| {
                type_error(
                    "Failed to construct 'FormData': parameter 1 is not of type 'HTMLFormElement'.",
                )
            })?;
            form.into_iter()
                .map(|(name, value)| (name, Entry::Text(value)))
                .collect()
        }
    };
    Ok(Value::Object(new_form_data(entries)))
}

/// The entries of `object` when it is a FormData, with File values replaced
/// by their file names (the string conversion `URLSearchParams` applies).
pub(crate) fn string_entries(object: &Object) -> Option<Vec<(String, String)>> {
    let state = object.internal::<State>()?;
    let entries = state.entries.lock().unwrap();
    Some(
        entries
            .iter()
            .map(|(name, entry)| (name.clone(), entry.to_text()))
            .collect(),
    )
}

/// Serializes a request/response body object: a FormData becomes
/// `multipart/form-data` with a fresh boundary, a Blob or File its bytes and
/// (when non-empty) its type, and a `URLSearchParams` its urlencoded string
/// with the matching charset content type. Returns `(bytes, content_type)`
/// or `None` for any other value.
pub(crate) fn encode_body(value: &Value) -> Option<(Vec<u8>, Option<String>)> {
    let Value::Object(object) = value else {
        return None;
    };
    if let Some(state) = object.internal::<State>() {
        let boundary = boundary();
        let entries = state.entries.lock().unwrap().clone();
        return Some((
            encode_multipart(&entries, &boundary),
            Some(format!("multipart/form-data; boundary={boundary}")),
        ));
    }
    if let Some(bytes) = crate::blob::bytes_of(object) {
        let content_type = object
            .get("type")
            .map(|value| value.to_string())
            .filter(|value| !value.is_empty());
        return Some((bytes.to_vec(), content_type));
    }
    crate::url::encode_search_params(object).map(|text| {
        (
            text.into_bytes(),
            Some("application/x-www-form-urlencoded;charset=UTF-8".to_owned()),
        )
    })
}

fn boundary() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut seed = (now_millis() as u64)
        ^ COUNTER
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ u64::from(std::process::id()) << 32;
    const ALPHABET: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let mut text = String::from("----byuiformboundary");
    for _ in 0..16 {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        text.push(ALPHABET[(seed >> 33) as usize % ALPHABET.len()] as char);
    }
    text
}

fn escape_field(value: &str) -> String {
    value
        .replace('\r', "%0D")
        .replace('\n', "%0A")
        .replace('"', "%22")
}

/// Encodes `entries` as `multipart/form-data` with `boundary`.
fn encode_multipart(entries: &[(String, Entry)], boundary: &str) -> Vec<u8> {
    let mut output = Vec::new();
    for (name, entry) in entries {
        output.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        let name = escape_field(&normalize_newlines(name));
        match entry {
            Entry::Text(text) => {
                output.extend_from_slice(
                    format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
                );
                output.extend_from_slice(normalize_newlines(text).as_bytes());
            }
            Entry::File(file) => {
                let filename = file
                    .get("name")
                    .map(|name| escape_field(&name.to_string()))
                    .unwrap_or_default();
                let content_type = file
                    .get("type")
                    .map(|value| value.to_string())
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| "application/octet-stream".to_owned());
                output.extend_from_slice(
                    format!(
                        "Content-Disposition: form-data; name=\"{name}\"; filename=\"{filename}\"\r\nContent-Type: {content_type}\r\n\r\n"
                    )
                    .as_bytes(),
                );
                if let Some(bytes) = crate::blob::bytes_of(file) {
                    output.extend_from_slice(&bytes);
                }
            }
        }
        output.extend_from_slice(b"\r\n");
    }
    output.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    output
}

/// Converts lone `\r` and `\n` to `\r\n`.
fn normalize_newlines(value: &str) -> String {
    value
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\n', "\r\n")
}

/// Registers the `FormData` constructor as a global and a `window` property.
pub(crate) fn register(realm: &mut Realm) -> JsResult<()> {
    let constructor = Function::from_host_constructor(
        "FormData",
        Arc::new(|_| Err(JsError::runtime("FormData constructor requires 'new'"))),
        Arc::new(construct),
    );
    let prototype = crate::interfaces::shared_prototype("FormData");
    crate::interfaces::attach(&constructor, &prototype);
    crate::interfaces::declare_methods(
        &prototype,
        &[
            "append", "delete", "get", "getAll", "has", "set", "forEach", "entries", "keys",
            "values",
        ],
    );
    crate::interfaces::expose(realm, "FormData", Value::Function(constructor))
}

#[cfg(test)]
mod tests {
    use js::{Realm, Value};

    fn realm() -> Realm {
        let mut realm = Realm::new();
        crate::register_window_with_url(&mut realm, "https://example.test/").unwrap();
        realm
    }

    #[test]
    fn entry_list_operations() {
        let realm = realm();
        assert_eq!(
            realm.evaluate_script(
                "var f = new FormData(); f.append('a', '1'); f.append('a', '2'); f.append('b', 'x');\
                 f.set('a', '9'); f.append('c', new Blob(['hi'], {type: 'text/plain'}));\
                 f.append('d', new File(['z'], 'z.txt'), 'renamed.txt');\
                 var keys = []; for (var e of f) { keys.push(e[0]); }\
                 var seen = []; f.forEach(function (v, k) { seen.push(k); });\
                 var out = [f.get('a'), f.getAll('a').length, f.has('b'), f.has('q'), f.get('q'),\
                  f.get('c') instanceof File, f.get('c').name, f.get('c').size,\
                  f.get('d').name, keys.join('+'), seen.join('+'), [...f.values()].length];\
                 f.delete('b'); out.push(f.has('b')); out.join()"
            ),
            Ok(Value::String(
                "9,1,true,false,,true,blob,2,renamed.txt,a+b+c+d,a+b+c+d,4,false".into()
            ))
        );
    }

    #[test]
    fn multipart_body_encoding() {
        let realm = realm();
        assert_eq!(
            realm.evaluate_script(
                "var f = new FormData(); f.append('t', 'v'); f.append('f', new File(['abc'], 'a\"b.txt', {type: 'text/plain'}));"
            )
            .map(|_| ()),
            Ok(())
        );
        let Ok(Value::Object(form)) = realm.evaluate_script("f") else {
            panic!("form should be an object");
        };
        let (bytes, content_type) = super::encode_body(&Value::Object(form)).unwrap();
        let content_type = content_type.unwrap();
        let boundary = content_type
            .strip_prefix("multipart/form-data; boundary=")
            .unwrap();
        let expected = format!(
            "--{b}\r\nContent-Disposition: form-data; name=\"t\"\r\n\r\nv\r\n--{b}\r\nContent-Disposition: form-data; name=\"f\"; filename=\"a%22b.txt\"\r\nContent-Type: text/plain\r\n\r\nabc\r\n--{b}--\r\n",
            b = boundary
        );
        assert_eq!(String::from_utf8(bytes).unwrap(), expected);
    }

    #[test]
    fn form_element_and_url_search_params() {
        let mut realm = realm();
        let markup = "<form id=form><input name=q value='a b'><input name=off disabled value=1>\
            <input type=checkbox name=c value=y checked><input type=checkbox name=n value=z>\
            <select name=s><option value=o1>1</option><option value=o2 selected>2</option></select>\
            <textarea name=t>txt</textarea><input type=submit name=go value=Go></form>";
        crate::register_document(
            &mut realm,
            crate::Document::from_html_document(&html::parse_raw_html(markup)),
        )
        .unwrap();
        assert_eq!(
            realm.evaluate_script(
                "var form = document.getElementById('form');\
                 var f = new FormData(form);\
                 [[...f.keys()].join('+'), f.get('q'), f.get('s'), f.get('t'),\
                  new URLSearchParams(f).toString()].join('|')"
            ),
            Ok(Value::String(
                "q+c+s+t|a b|o2|txt|q=a+b&c=y&s=o2&t=txt".into()
            ))
        );
    }

    #[test]
    fn fetch_init_serializes_form_data_and_blob_bodies() {
        let realm = realm();
        let Ok(Value::Object(init)) = realm.evaluate_script(
            "var f = new FormData(); f.append('k', 'v');\
             ({method: 'POST', body: f})",
        ) else {
            panic!("init should be an object");
        };
        let mut request = net::Request::get("https://example.test/upload");
        crate::fetch::apply_init(&mut request, Some(&Value::Object(init))).unwrap();
        let content_type = request.headers().get("content-type").unwrap();
        assert!(content_type.starts_with("multipart/form-data; boundary="));
        assert!(request.body().is_some());

        let Ok(Value::Object(init)) = realm
            .evaluate_script("({method: 'POST', body: new Blob(['x'], {type: 'text/plain'})})")
        else {
            panic!("init should be an object");
        };
        let mut request = net::Request::get("https://example.test/upload");
        crate::fetch::apply_init(&mut request, Some(&Value::Object(init))).unwrap();
        assert_eq!(
            request.headers().get("content-type").as_deref(),
            Some("text/plain")
        );
    }

    #[test]
    fn response_with_form_data_body_round_trips() {
        let realm = realm();
        realm
            .evaluate_script(
                "var f = new FormData(); f.append('k', 'v'); f.append('u', new File(['abc'], 'a.txt', {type: 'text/plain'}));\
                 var r = new Response(f); var out = '';\
                 r.formData().then(function (g) { out = g.get('k') + g.get('u').name + g.get('u').size + (g instanceof FormData); });",
            )
            .unwrap();
        let Some(Value::Object(window)) = realm.registered_global_value("window") else {
            panic!("window should be registered");
        };
        crate::run_window_microtasks(&window).unwrap();
        assert_eq!(
            realm.evaluate_script("out"),
            Ok(Value::String("va.txt3true".into()))
        );
    }
}
