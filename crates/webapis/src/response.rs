//! JavaScript binding for the Fetch `Response` interface.
//!
//! Body readers settle native promises. Bodies are buffered because the
//! JavaScript engine does not yet expose live ReadableStreams.

mod form_data;

use std::sync::{Arc, Mutex};

use js::{Function, JsError, JsResult, Object, Realm, Value};
use net::{HeaderGuard, Headers};

use crate::fetch::{fulfilled, rejected};
use crate::interfaces;

#[derive(Clone)]
enum ResponseBody {
    Null,
    Unread(Arc<[u8]>),
    Consumed,
}

impl ResponseBody {
    fn consume(&mut self) -> Option<Arc<[u8]>> {
        match self {
            Self::Null => Some(Arc::from([])),
            Self::Consumed => None,
            Self::Unread(bytes) => {
                let bytes = Arc::clone(bytes);
                *self = Self::Consumed;
                Some(bytes)
            }
        }
    }
}

fn header_list(value: Option<&Value>) -> JsResult<Headers> {
    crate::headers::parse(value, net::HeaderGuard::Response)
}

// MIME parameter parsing and canonical serialization are not available here.
fn blob_media_type(headers: &Headers) -> String {
    let Some(header) = headers.get("content-type") else {
        return String::new();
    };
    let header = header.trim();
    let (essence, _) = header.split_once(';').unwrap_or((header, ""));
    let is_token = |token: &str| {
        !token.is_empty()
            && token
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
    };
    if !essence
        .trim_end()
        .split_once('/')
        .is_some_and(|(kind, subtype)| is_token(kind) && is_token(subtype))
        || essence.trim_end() == "*/*"
        || !header.bytes().all(|byte| (b' '..=b'~').contains(&byte))
    {
        return String::new();
    }
    header.to_ascii_lowercase()
}

// The engine has no native Blob, so the buffered binding exposes byte size,
// media type, and repeated UTF-8 text reads through a Promise.
// It does not provide a Blob constructor, slices or streams.
fn buffered_blob(bytes: Arc<[u8]>, media_type: String) -> Value {
    let blob = Object::new();
    blob.set_read_only("size", Value::Number(bytes.len() as f64));
    blob.set_read_only("type", Value::String(media_type));
    let binary = Arc::clone(&bytes);
    blob.set_method(
        "arrayBuffer",
        Arc::new(move |_| {
            Ok(fulfilled(Value::Object(Object::from_array_buffer_bytes(
                binary.to_vec(),
            ))))
        }),
    );
    blob.set_method(
        "text",
        Arc::new(move |_| {
            let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
            Ok(fulfilled(Value::String(
                String::from_utf8_lossy(bytes).into_owned(),
            )))
        }),
    );
    Value::Object(blob)
}

fn body_methods(object: &Object, body: &Arc<Mutex<ResponseBody>>, headers: &Arc<Mutex<Headers>>) {
    let used = Arc::clone(body);
    object.define_accessor(
        "bodyUsed",
        Arc::new(move || {
            Ok(Value::Boolean(matches!(
                *used.lock().unwrap(),
                ResponseBody::Consumed
            )))
        }),
        None,
    );
    for method in ["text", "json", "arrayBuffer", "blob"] {
        let body = Arc::clone(body);
        let headers = Arc::clone(headers);
        object.set_method(
            method,
            Arc::new(move |_| {
                let Some(bytes) = body.lock().unwrap().consume() else {
                    return rejected("body is unusable");
                };
                let value = match method {
                    "arrayBuffer" => Value::Object(Object::from_array_buffer_bytes(bytes.to_vec())),
                    "blob" => buffered_blob(bytes, blob_media_type(&headers.lock().unwrap())),
                    "json" => {
                        let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
                        return match js::runtime::parse_json(&String::from_utf8_lossy(text)) {
                            Ok(value) => Ok(fulfilled(value)),
                            Err(error) => {
                                Ok(js::runtime::rejected_promise(error.into_caught_value()))
                            }
                        };
                    }
                    _ => {
                        let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
                        Value::String(String::from_utf8_lossy(text).into_owned())
                    }
                };
                Ok(fulfilled(value))
            }),
        );
    }
    form_data::install(object, Arc::clone(body), Arc::clone(headers));
}

#[derive(Clone)]
struct ResponseMetadata {
    status: u16,
    status_text: String,
    url: String,
    redirected: bool,
    response_type: String,
}

/// Builds a JavaScript response from owned bytes, or `None` for a null body.
///
/// Clones share unread immutable bytes with separate consumption state.
/// JavaScript ReadableStream access, locking and live teeing are unavailable.
pub(crate) fn make_response(
    body: impl Into<Option<Vec<u8>>>,
    status: u16,
    status_text: String,
    headers: Headers,
    url: String,
    redirected: bool,
    response_type: String,
) -> Object {
    wrap(
        body.into().map_or(ResponseBody::Null, |bytes| {
            ResponseBody::Unread(bytes.into())
        }),
        headers,
        ResponseMetadata {
            status,
            status_text,
            url,
            redirected,
            response_type,
        },
    )
}

fn wrap(body: ResponseBody, headers: Headers, metadata: ResponseMetadata) -> Object {
    let object = Object::new();
    let body = Arc::new(Mutex::new(body));
    let headers = Arc::new(Mutex::new(headers));
    object.set_read_only("status", Value::Number(metadata.status.into()));
    object.set_read_only("statusText", Value::String(metadata.status_text.clone()));
    object.set_read_only("ok", Value::Boolean((200..=299).contains(&metadata.status)));
    object.set_read_only("url", Value::String(metadata.url.clone()));
    object.set_read_only("redirected", Value::Boolean(metadata.redirected));
    object.set_read_only("type", Value::String(metadata.response_type.clone()));
    object.set_read_only(
        "headers",
        Value::Object(crate::headers::wrap(Arc::clone(&headers))),
    );
    // The JS engine has no ReadableStream implementation yet. `body` is
    // intentionally null until that API exists; consumption helpers remain
    // fully supported for buffered responses.
    object.set_read_only("body", Value::Null);
    body_methods(&object, &body, &headers);
    object.set_method(
        "clone",
        Arc::new(move |_| {
            let body = body.lock().unwrap().clone();
            if matches!(body, ResponseBody::Consumed) {
                return Err(JsError::thrown(interfaces::type_error(
                    "response body is unusable",
                )));
            }
            let headers = headers.lock().unwrap().clone();
            Ok(Value::Object(wrap(body, headers, metadata.clone())))
        }),
    );
    interfaces::adopt(&object, &interfaces::shared_prototype("Response"));
    object
}

fn status_text(value: Option<&Value>) -> JsResult<String> {
    let text = value.map_or_else(String::new, Value::to_string);
    if text
        .chars()
        .any(|character| character <= '\u{001f}' || character == '\u{007f}')
    {
        return Err(JsError::new(
            "TypeError: statusText must not contain control characters",
        ));
    }
    Ok(text)
}

fn json_body(value: Option<&Value>) -> JsResult<Vec<u8>> {
    let Some(value) = value else {
        return Ok(b"null".to_vec());
    };
    let text = match value {
        Value::Null => "null".to_owned(),
        Value::Boolean(value) => value.to_string(),
        Value::Number(value) if value.is_finite() => value.to_string(),
        Value::Number(_) => "null".to_owned(),
        Value::String(value) => format!(
            "\"{}\"",
            value
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('\n', "\\n")
                .replace('\r', "\\r")
        ),
        Value::Array(_) => {
            return Err(JsError::new(
                "TypeError: Response.json does not support array values yet",
            ));
        }
        Value::Object(_) | Value::Function(_) | Value::Undefined => {
            return Err(JsError::new(
                "TypeError: Response.json does not support object values yet",
            ));
        }
    };
    Ok(text.into_bytes())
}

fn construct(arguments: &[Value]) -> JsResult<Value> {
    let encoded = arguments.first().and_then(crate::form_data::encode_body);
    let body = match arguments.first() {
        None | Some(Value::Null) | Some(Value::Undefined) => None,
        Some(_) if encoded.is_some() => encoded.as_ref().map(|(bytes, _)| bytes.clone()),
        Some(Value::String(value)) => Some(value.as_bytes().to_vec()),
        Some(value @ Value::Object(object)) => Some(
            object
                .copy_buffer_source_bytes()
                .unwrap_or_else(|| value.to_string().into_bytes()),
        ),
        Some(value) => Some(value.to_string().into_bytes()),
    };
    let init = match arguments.get(1) {
        Some(Value::Object(object)) => Some(object),
        _ => None,
    };
    let status = init
        .and_then(|value| value.get("status"))
        .map_or(200, |value| value.to_string().parse().unwrap_or(200));
    if !(200..=599).contains(&status) {
        return Err(JsError::new(
            "RangeError: status must be between 200 and 599",
        ));
    }
    if matches!(status, 204 | 205 | 304) && body.is_some() {
        return Err(JsError::thrown(interfaces::type_error(
            "response status does not allow a body",
        )));
    }
    let status_text = status_text(init.and_then(|value| value.get("statusText")).as_ref())?;
    let headers_value = init.and_then(|value| value.get("headers"));
    let mut headers = header_list(headers_value.as_ref())?;
    if let Some((_, Some(content_type))) = &encoded
        && headers.get("content-type").is_none()
    {
        // `set_str` fails only for invalid values; generated types are valid.
        let _ = headers.set_str("content-type", content_type);
    }
    Ok(Value::Object(make_response(
        body,
        status,
        status_text,
        headers,
        String::new(),
        false,
        "default".into(),
    )))
}

fn redirect(arguments: &[Value], base: Option<&str>) -> JsResult<Value> {
    let invalid_url = || JsError::thrown(interfaces::type_error("Invalid redirect URL"));
    let input = arguments.first().ok_or_else(invalid_url)?.to_string();
    let base = base.and_then(|base| net::Url::parse(base).ok());
    let url = net::Url::options()
        .base_url(base.as_ref())
        .parse(&input)
        .map_err(|_| invalid_url())?;
    // Accept the primitive numeric forms that this binding can coerce.
    let status = match arguments.get(1) {
        None | Some(Value::Undefined) => 302,
        Some(value) => {
            let number = match value {
                Value::Number(number) => *number,
                _ => value.to_string().trim().parse::<f64>().unwrap_or_default(),
            };
            number.trunc().rem_euclid(65_536.0) as u16
        }
    };
    if ![301, 302, 303, 307, 308].contains(&status) {
        let error = Object::with_prototype(Some(js::runtime::error_prototype("RangeError")));
        error.set("message", Value::String("invalid redirect status".into()));
        return Err(JsError::thrown(Value::Object(error)));
    }
    let mut headers = Headers::with_guard(HeaderGuard::Response);
    headers
        .set_str("location", url.as_str())
        .map_err(|error| JsError::runtime(error.to_string()))?;
    Ok(Value::Object(make_response(
        None,
        status,
        String::new(),
        headers.into_immutable(),
        String::new(),
        false,
        "default".into(),
    )))
}

/// Installs the Fetch `Response` constructor and static methods.
/// Redirects resolve against the live document base or the window location.
pub(crate) fn register(realm: &mut Realm, window: &Object, location: &Object) -> JsResult<()> {
    let constructor = Function::from_host_constructor(
        "Response",
        Arc::new(|_| {
            Err(JsError::new(
                "TypeError: Response constructor requires 'new'",
            ))
        }),
        Arc::new(construct),
    );
    let prototype = crate::interfaces::shared_prototype("Response");
    crate::interfaces::attach(&constructor, &prototype);
    crate::interfaces::declare_methods(
        &prototype,
        &["clone", "arrayBuffer", "blob", "formData", "json", "text"],
    );
    let error = Function::from_host(
        "error",
        Arc::new(|_| {
            Ok(Value::Object(make_response(
                None,
                0,
                String::new(),
                net::Response::network_error().headers,
                String::new(),
                false,
                "error".into(),
            )))
        }),
    );
    let redirect_window = window.downgrade();
    let location = location.clone();
    let redirect = Function::from_host(
        "redirect",
        Arc::new(move |args| {
            let base = redirect_window
                .upgrade()
                .and_then(|window| window.get("document"))
                .and_then(|document| match document {
                    Value::Object(document) => document.get("baseURI"),
                    _ => None,
                })
                .or_else(|| location.get("href"));
            let base = match &base {
                Some(Value::String(base)) => Some(base.as_str()),
                _ => None,
            };
            redirect(args, base)
        }),
    );
    let json = Function::from_host(
        "json",
        Arc::new(|args| {
            let body = json_body(args.first())?;
            let mut headers = Headers::with_guard(HeaderGuard::Response);
            headers
                .set_str("content-type", "application/json")
                .map_err(|error| JsError::new(error.to_string()))?;
            Ok(Value::Object(make_response(
                body,
                200,
                "OK".into(),
                headers,
                String::new(),
                false,
                "default".into(),
            )))
        }),
    );
    constructor.set_own_property("error", Value::Function(error));
    constructor.set_own_property("redirect", Value::Function(redirect));
    constructor.set_own_property("json", Value::Function(json));
    window.set_read_only("Response", Value::Function(constructor.clone()));
    realm.register_global_value("Response", Value::Function(constructor))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verify(script: &str) {
        let mut realm = Realm::new();
        let window =
            crate::register_window_with_url(&mut realm, "https://example.test/dir/page").unwrap();
        realm.evaluate_script(script).unwrap();
        crate::run_window_microtasks(&window).unwrap();
        assert_eq!(realm.evaluate_script("result"), Ok(Value::Boolean(true)));
    }

    #[test]
    fn array_buffer_preserves_binary_bytes_and_supports_typed_array_views() {
        verify(
            r#"
            let result = false;
            const input = new Uint8Array(new ArrayBuffer(3));
            input[0] = 0;
            input[1] = 128;
            input[2] = 255;
            const binary = new ArrayBuffer(3);
            new Uint8Array(binary).set(input);
                const bounded = new Uint8Array(binary, 1, 1);
                const viewResponse = new Response(bounded);
                const response = new Response(binary);
            new Uint8Array(binary)[1] = 42;
            response.arrayBuffer().then(buffer => {
                const bytes = new Uint8Array(buffer);
                const sliced = new Uint8Array(buffer.slice(-2));
                bytes[1] = 7;
                    return Promise.all([viewResponse.arrayBuffer(),
                        response.text().catch(error => error)]).then(values => {
                    result = buffer instanceof ArrayBuffer && buffer.byteLength === 3 &&
                        bytes[0] === 0 && bytes[2] === 255 && new Uint8Array(buffer)[1] === 7 &&
                        sliced[0] === 128 && sliced[1] === 255 && response.bodyUsed &&
                            bounded.buffer === binary && bounded[0] === 42 &&
                            values[0].byteLength === 1 && new Uint8Array(values[0])[0] === 128 &&
                            values[1] instanceof TypeError;
                });
            });
        "#,
        );
    }

    #[test]
    fn blob_reports_type_size_and_independent_reads() {
        verify(
            r#"
            let result = false;
            const response = new Response('é', {headers: {'Content-Type': 'Text/Plain'}});
            response.blob().then(blob => Promise.all([blob.text(), blob.arrayBuffer(), response.text()
                .catch(error => error instanceof TypeError)]).then(values => {
                    result = blob.size === 2 && blob.type === 'text/plain' &&
                        values[0] === 'é' && new Uint8Array(values[1])[0] === 195 &&
                        values[2] && response.bodyUsed;
                }));
        "#,
        );
    }

    #[test]
    fn clone_copies_metadata_and_headers_but_tracks_reads_independently() {
        verify(
            r#"
            let result = false;
            const response = new Response('hello', {status: 201, statusText: 'Created',
                headers: {'x-test': 'first'}});
            response.headers.append('X-Test', 'second');
            const copy = response.clone();
            response.headers.delete('x-test');
            let consumed = false;
            let badReceiver = false;
            const read = copy.text();
            try { copy.clone(); } catch (error) { consumed = error instanceof TypeError; }
            try { Response.prototype.clone.call({}); }
            catch (error) { badReceiver = error instanceof TypeError; }
            const independent = !response.bodyUsed;
            Promise.all([read, response.text()]).then(values => {
                result = copy instanceof Response && copy.headers instanceof Headers &&
                    copy.headers !== response.headers && response.headers.get('x-test') === null &&
                    copy.headers.get('x-test') === 'first, second' &&
                    copy.status === 201 && copy.statusText === 'Created' && copy.ok &&
                    values[0] === 'hello' && values[1] === 'hello' &&
                    consumed && badReceiver && independent;
            });
        "#,
        );
    }

    #[test]
    fn error_has_an_immutable_null_body_that_remains_cloneable() {
        verify(
            r#"
            let result = false;
            const error = Response.error();
            let immutable = false;
            try { error.headers.set('x-test', 'oops'); }
            catch (reason) { immutable = reason instanceof TypeError; }
            const read = error.text();
            const copy = error.clone();
            Promise.all([read, copy.arrayBuffer()]).then(values => {
                result = error instanceof Response && copy.type === 'error' &&
                    copy.status === 0 && !copy.ok && copy.url === '' && !copy.redirected &&
                    immutable && !error.bodyUsed && !copy.bodyUsed && copy.body === null &&
                    values[0] === '' && values[1].byteLength === 0;
            });
        "#,
        );
    }

    #[test]
    fn redirect_resolves_relative_urls_and_rejects_invalid_inputs() {
        verify(
            r#"
            let result = false;
            const redirect = Response.redirect('../next path#top', 307);
            let immutable = false;
            let invalidStatus = false;
            let invalidUrl = false;
            try { redirect.headers.delete('location'); }
            catch (error) { immutable = error instanceof TypeError; }
            try { Response.redirect('/next', 300); }
            catch (error) { invalidStatus = error instanceof RangeError; }
            try { Response.redirect('http://['); }
            catch (error) { invalidUrl = error instanceof TypeError; }
            redirect.text().then(text => {
                result = redirect.status === 307 && redirect.url === '' &&
                    redirect.headers.get('location') === 'https://example.test/next%20path#top' &&
                    !redirect.bodyUsed && text === '' && immutable && invalidStatus && invalidUrl;
            });
        "#,
        );
    }
}
