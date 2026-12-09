//! Buffered `Response.formData()` and its JavaScript result bindings.

use std::sync::{Arc, Mutex};

use js::{Object, Value};
use net::{Blob, FormData, FormDataEntry, Headers};

use super::{ResponseBody, fulfilled, rejected};
use crate::form_data::Entry;

/// Adds the form-data reader using the same consumption state as the other
/// response body readers.
///
/// The returned Promise resolves to a global-`FormData` instance. File parts
/// are `File` objects whose `lastModified` is 0, because multipart bodies
/// carry no modification time.
pub(super) fn install(
    response: &Object,
    body: Arc<Mutex<ResponseBody>>,
    headers: Arc<Mutex<Headers>>,
) {
    response.set_method(
        "formData",
        Arc::new(move |_| {
            let Some(bytes) = body.lock().unwrap().consume() else {
                return rejected("body is unusable");
            };
            let Some(content_type) = headers.lock().unwrap().get("content-type") else {
                return rejected("missing Content-Type");
            };
            match FormData::from_bytes(&content_type, &bytes) {
                Ok(form) => Ok(fulfilled(Value::Object(form_object(&form)))),
                Err(error) => rejected(error.to_string()),
            }
        }),
    );
}

fn form_object(form: &FormData) -> Object {
    let entries = form
        .entries()
        .map(|(name, entry)| {
            let entry = match entry {
                FormDataEntry::Text(text) => Entry::Text(text.clone()),
                FormDataEntry::File { blob, filename } => {
                    Entry::File(file_object(blob, filename.as_deref().unwrap_or("blob")))
                }
            };
            (name.to_owned(), entry)
        })
        .collect();
    crate::form_data::new_form_data(entries)
}

fn file_object(blob: &Blob, filename: &str) -> Object {
    let media_type = blob
        .media_type()
        .and_then(|header| header.to_str().ok())
        .unwrap_or("text/plain")
        .to_ascii_lowercase();
    crate::blob::file_object(blob.bytes().to_vec(), media_type, filename, 0.0)
}

#[cfg(test)]
mod tests {
    use js::{Realm, Value};

    fn evaluate(script: &str) -> Value {
        let mut realm = Realm::new();
        let window = crate::register_window_with_url(&mut realm, "https://example.test/").unwrap();
        realm.evaluate_script(script).unwrap();
        crate::run_window_microtasks(&window).unwrap();
        realm.evaluate_script("result()").unwrap()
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
                response.text().catch(error => { rejected = error instanceof TypeError; });
                const result = () => wasUnused && checked && response.bodyUsed && rejected;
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
                const result = () => checked;
                "#,
            ),
            Value::Boolean(true),
        );
    }

    #[test]
    fn invalid_or_unusable_body_rejects_the_promise() {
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
                    if (error instanceof TypeError) { rejections += 1; }
                });
                const result = () => rejections === 4 && missing.bodyUsed &&
                    unsupported.bodyUsed && malformed.bodyUsed;
                "#,
            ),
            Value::Boolean(true),
        );
    }
}
