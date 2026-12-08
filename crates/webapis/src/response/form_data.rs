//! Buffered `Response.formData()` and its JavaScript result bindings.

use std::sync::{Arc, Mutex};

use js::{JsError, JsResult, Object, Value};
use net::{Blob, FormData, FormDataEntry, Headers};

use super::{fulfilled, rejected};

/// Adds the form-data reader using the same consumption state as the other
/// response body readers.
///
/// Results use the engine's synchronous thenable convention. The resolved
/// object supports `get`, `getAll`, and `has`. It has no global FormData
/// constructor, mutation methods, or iterator protocol. File parts expose
/// `name`, `size`, `type`, and `text()`.
pub(super) fn install(
    response: &Object,
    body: Arc<Mutex<Option<Vec<u8>>>>,
    used: Arc<Mutex<bool>>,
    headers: &Headers,
) {
    let content_type = headers.get("content-type");
    response.set_method(
        "formData",
        Arc::new(move |_| {
            let bytes = {
                let mut used = used.lock().unwrap();
                if *used {
                    return Ok(rejected("TypeError: body is unusable"));
                }
                *used = true;
                body.lock().unwrap().take().unwrap_or_default()
            };
            let Some(content_type) = content_type.as_deref() else {
                return Ok(rejected("TypeError: missing Content-Type"));
            };
            match FormData::from_bytes(content_type, &bytes) {
                Ok(form) => Ok(fulfilled(Value::Object(form_object(&form)))),
                Err(error) => Ok(rejected(format!("TypeError: {error}"))),
            }
        }),
    );
}

fn field_name(args: &[Value]) -> JsResult<String> {
    args.first()
        .map(Value::to_string)
        .ok_or_else(|| JsError::new("TypeError: field name is required"))
}

fn form_object(form: &FormData) -> Object {
    let entries: Arc<[(String, Value)]> = form
        .entries()
        .map(|(name, entry)| {
            let value = match entry {
                FormDataEntry::Text(text) => Value::String(text.clone()),
                FormDataEntry::File { blob, filename } => {
                    Value::Object(file_object(blob, filename.as_deref().unwrap_or("blob")))
                }
            };
            (name.to_owned(), value)
        })
        .collect();
    let object = Object::new();
    let entries_for_get = Arc::clone(&entries);
    object.set_method(
        "get",
        Arc::new(move |args| {
            let name = field_name(args)?;
            Ok(entries_for_get
                .iter()
                .find(|(key, _)| key == &name)
                .map_or(Value::Null, |(_, value)| value.clone()))
        }),
    );
    let entries_for_get_all = Arc::clone(&entries);
    object.set_method(
        "getAll",
        Arc::new(move |args| {
            let name = field_name(args)?;
            let array = Object::new();
            let mut length = 0;
            for (index, (_, value)) in entries_for_get_all
                .iter()
                .filter(|(key, _)| key == &name)
                .enumerate()
            {
                array.set(index.to_string(), value.clone());
                length = index + 1;
            }
            array.set("length", Value::Number(length as f64));
            Ok(Value::Array(array))
        }),
    );
    object.set_method(
        "has",
        Arc::new(move |args| {
            let name = field_name(args)?;
            Ok(Value::Boolean(entries.iter().any(|(key, _)| key == &name)))
        }),
    );
    object
}

fn file_object(blob: &Blob, filename: &str) -> Object {
    let file = Object::new();
    let bytes = blob.bytes().to_vec();
    let media_type = blob
        .media_type()
        .and_then(|header| header.to_str().ok())
        .unwrap_or("text/plain")
        .to_ascii_lowercase();
    file.set_read_only("name", Value::String(filename.to_owned()));
    file.set_read_only("size", Value::Number(bytes.len() as f64));
    file.set_read_only("type", Value::String(media_type));
    file.set_method(
        "text",
        Arc::new(move |_| {
            Ok(fulfilled(Value::String(
                String::from_utf8_lossy(&bytes).into_owned(),
            )))
        }),
    );
    file
}

#[cfg(test)]
mod tests {
    use js::{Realm, Value};

    fn evaluate(script: &str) -> Value {
        let mut realm = Realm::new();
        crate::register_window(&mut realm).unwrap();
        realm.evaluate_script(script).unwrap()
    }

    #[test]
    fn url_encoded_form_preserves_duplicate_fields_and_consumes_the_body() {
        assert_eq!(
            evaluate(
                r#"
                const response = new Response('name=Ada+Lovelace&name=Grace%20Hopper&empty=', {
                    headers: { 'Content-Type': 'Application/X-Www-Form-Urlencoded; charset=UTF-8' }
                });
                const wasUnused = response.bodyUsed === false;
                let checked = false;
                response.formData().then(form => {
                    const names = form.getAll('name');
                    checked = form.get('name') === 'Ada Lovelace' &&
                        names.length === 2 && names[0] === 'Ada Lovelace' &&
                        names[1] === 'Grace Hopper' && form.get('empty') === '' &&
                        form.has('empty') && !form.has('absent') &&
                        form.get('absent') === null && form.getAll('absent').length === 0;
                });
                let rejected = false;
                response.text().catch(error => { rejected = error === 'TypeError: body is unusable'; });
                wasUnused && checked && response.bodyUsed && rejected;
                "#,
            ),
            Value::Boolean(true),
        );
    }

    #[test]
    fn multipart_form_exposes_text_and_file_parts() {
        assert_eq!(
            evaluate(
                r#"
                const body = '--sample\r\nContent-Disposition: form-data; name="caption"\r\n\r\nNotes\r\n' +
                    '--sample\r\nContent-Disposition: form-data; name="upload"; filename="notes.txt"\r\n' +
                    'Content-Type: Text/Plain\r\n\r\nhello\r\n--sample--\r\n';
                const response = new Response(body, {
                    headers: { 'Content-Type': 'multipart/form-data; boundary="sample"' }
                });
                let checked = false;
                response.formData().then(form => {
                    const file = form.get('upload');
                    file.text().then(text => {
                        checked = form.get('caption') === 'Notes' && file.name === 'notes.txt' &&
                            file.type === 'text/plain' && file.size === 5 && text === 'hello';
                    });
                });
                checked;
                "#,
            ),
            Value::Boolean(true),
        );
    }

    #[test]
    fn invalid_or_unusable_body_rejects_the_thenable() {
        assert_eq!(
            evaluate(
                r#"
                const missing = new Response('a=1');
                const unsupported = new Response('--demo--\r\n', {
                    headers: { 'Content-Type': 'text/plain; boundary=demo' }
                });
                const malformed = new Response('--demo\r\n', {
                    headers: { 'Content-Type': 'multipart/form-data; boundary=demo' }
                });
                let rejections = 0;
                missing.formData().catch(error => { rejections += 1; });
                unsupported.formData().catch(error => { rejections += 1; });
                malformed.formData().catch(error => { rejections += 1; });
                malformed.formData().catch(error => {
                    if (error === 'TypeError: body is unusable') { rejections += 1; }
                });
                rejections === 4 && missing.bodyUsed && unsupported.bodyUsed && malformed.bodyUsed;
                "#,
            ),
            Value::Boolean(true),
        );
    }
}
