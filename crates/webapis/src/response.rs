//! JavaScript binding for the Fetch `Response` interface.

mod form_data;

use std::sync::{Arc, Mutex};

use js::{Function, JsError, JsResult, Object, Realm, Value};
use net::{HeaderName, HeaderValue, Headers};

fn fulfilled(value: Value) -> Value {
    let thenable = Object::new();
    let value_for_then = value.clone();
    thenable.set_method(
        "then",
        Arc::new(move |args| {
            if let Some(Value::Function(callback)) = args.first() {
                return callback.call(std::slice::from_ref(&value_for_then));
            }
            Ok(Value::Undefined)
        }),
    );
    Value::Object(thenable)
}

fn rejected(message: impl Into<String>) -> Value {
    let thenable = Object::new();
    let message = message.into();
    thenable.set_method(
        "catch",
        Arc::new(move |args| {
            if let Some(Value::Function(callback)) = args.first() {
                return callback.call(&[Value::String(message.clone())]);
            }
            Ok(Value::Undefined)
        }),
    );
    Value::Object(thenable)
}

fn header_list(value: Option<&Value>) -> JsResult<Headers> {
    let mut headers = Headers::new();
    let Some(Value::Object(object)) = value else {
        return Ok(headers);
    };
    for name in object.keys() {
        let Some(value) = object.get(&name) else {
            continue;
        };
        let name = HeaderName::try_from(name.as_str())
            .map_err(|_| JsError::new("TypeError: invalid header name"))?;
        let value = HeaderValue::try_from(value.to_string())
            .map_err(|_| JsError::new("TypeError: invalid header value"))?;
        headers
            .set(name, value)
            .map_err(|error| JsError::new(error.to_string()))?;
    }
    Ok(headers)
}

fn header_object(headers: &Headers) -> Object {
    let object = Object::new();
    for (name, value) in headers.iter() {
        object.set_read_only(name.as_str(), Value::String(value));
    }
    let headers_for_get = headers.clone();
    object.set_method(
        "get",
        Arc::new(move |args| {
            let Some(name) = args.first() else {
                return Ok(Value::Null);
            };
            Ok(headers_for_get
                .get(&name.to_string())
                .map_or(Value::Null, Value::String))
        }),
    );
    let headers_for_has = headers.clone();
    object.set_method(
        "has",
        Arc::new(move |args| {
            Ok(Value::Boolean(args.first().is_some_and(|name| {
                headers_for_has.has(&name.to_string())
            })))
        }),
    );
    object
}

// The response body helper receives the complete immutable response metadata
// so cloned/derived bodies can recreate the same public Response shape.
#[allow(clippy::too_many_arguments)]
fn body_methods(
    object: &Object,
    body: Arc<Mutex<Option<Vec<u8>>>>,
    status: u16,
    status_text: String,
    headers: Headers,
    url: String,
    redirected: bool,
    response_type: String,
) {
    let used = Arc::new(Mutex::new(false));
    let used_for_getter = Arc::clone(&used);
    object.define_accessor(
        "bodyUsed",
        Arc::new(move || Ok(Value::Boolean(*used_for_getter.lock().unwrap()))),
        None,
    );
    for (name, json) in [("text", false), ("json", true)] {
        let body = Arc::clone(&body);
        let used = Arc::clone(&used);
        object.set_method(
            name,
            Arc::new(move |_| {
                let mut used_state = used.lock().unwrap();
                if *used_state {
                    return Ok(rejected("TypeError: body is unusable"));
                }
                *used_state = true;
                let bytes = body.lock().unwrap().take().unwrap_or_default();
                if json {
                    let text = String::from_utf8(bytes)
                        .map_err(|_| JsError::new("SyntaxError: invalid JSON"))?;
                    return Realm::new()
                        .evaluate_script(&format!("({text})"))
                        .map(fulfilled);
                }
                Ok(fulfilled(Value::String(
                    String::from_utf8_lossy(&bytes).into_owned(),
                )))
            }),
        );
    }
    let body_for_buffer = Arc::clone(&body);
    let used_for_buffer = Arc::clone(&used);
    object.set_method(
        "arrayBuffer",
        Arc::new(move |_| {
            let mut used_state = used_for_buffer.lock().unwrap();
            if *used_state {
                return Ok(rejected("TypeError: body is unusable"));
            }
            *used_state = true;
            let bytes = body_for_buffer.lock().unwrap().take().unwrap_or_default();
            let array = Object::new();
            array.set_read_only("byteLength", Value::Number(bytes.len() as f64));
            Ok(fulfilled(Value::Object(array)))
        }),
    );
    form_data::install(object, Arc::clone(&body), Arc::clone(&used), &headers);

    let body_for_clone = Arc::clone(&body);
    let used_for_clone = Arc::clone(&used);
    object.set_method(
        "clone",
        Arc::new(move |_| {
            if *used_for_clone.lock().unwrap() {
                return Err(JsError::new("TypeError: response body is unusable"));
            }
            let bytes = body_for_clone
                .lock()
                .unwrap()
                .as_ref()
                .cloned()
                .unwrap_or_default();
            Ok(Value::Object(make_response(
                bytes,
                status,
                status_text.clone(),
                headers.clone(),
                url.clone(),
                redirected,
                response_type.clone(),
            )))
        }),
    );
}

pub(crate) fn make_response(
    body: Vec<u8>,
    status: u16,
    status_text: String,
    headers: Headers,
    url: String,
    redirected: bool,
    response_type: String,
) -> Object {
    let object = Object::new();
    object.set_read_only("status", Value::Number(status as f64));
    object.set_read_only("statusText", Value::String(status_text.clone()));
    object.set_read_only("ok", Value::Boolean((200..=299).contains(&status)));
    object.set_read_only("url", Value::String(url.clone()));
    object.set_read_only("redirected", Value::Boolean(redirected));
    object.set_read_only("type", Value::String(response_type.clone()));
    object.set_read_only("headers", Value::Object(header_object(&headers)));
    // The JS engine has no ReadableStream implementation yet. `body` is
    // intentionally null until that API exists; consumption helpers remain
    // fully supported for buffered responses.
    object.set_read_only("body", Value::Null);
    body_methods(
        &object,
        Arc::new(Mutex::new(Some(body))),
        status,
        status_text,
        headers,
        url,
        redirected,
        response_type,
    );
    crate::interfaces::adopt(&object, &crate::interfaces::shared_prototype("Response"));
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
    let body = match arguments.first() {
        None | Some(Value::Null) | Some(Value::Undefined) => Vec::new(),
        Some(Value::String(value)) => value.as_bytes().to_vec(),
        Some(value) => value.to_string().into_bytes(),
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
    let status_text = status_text(init.and_then(|value| value.get("statusText")).as_ref())?;
    let headers_value = init.and_then(|value| value.get("headers"));
    let headers = header_list(headers_value.as_ref())?;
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

/// Installs the Fetch `Response` constructor and static methods.
pub(crate) fn register(realm: &mut Realm, window: &Object) -> JsResult<()> {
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
                Vec::new(),
                0,
                String::new(),
                Headers::new(),
                String::new(),
                false,
                "error".into(),
            )))
        }),
    );
    let redirect = Function::from_host(
        "redirect",
        Arc::new(|args| {
            let url = args
                .first()
                .map(Value::to_string)
                .ok_or_else(|| JsError::new("TypeError: URL is required"))?;
            let status = args
                .get(1)
                .map_or(302, |value| value.to_string().parse().unwrap_or(302));
            if ![301, 302, 303, 307, 308].contains(&status) {
                return Err(JsError::new("RangeError: invalid redirect status"));
            }
            Ok(Value::Object(make_response(
                Vec::new(),
                status,
                String::new(),
                Headers::new(),
                url,
                false,
                "default".into(),
            )))
        }),
    );
    let json = Function::from_host(
        "json",
        Arc::new(|args| {
            let body = json_body(args.first())?;
            let mut headers = Headers::new();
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

    #[test]
    fn constructor_exposes_status_headers_and_body() {
        let init = Object::new();
        init.set("status", Value::Number(201.0));
        init.set("statusText", Value::String("Created".into()));
        let headers = Object::new();
        headers.set("Content-Type", Value::String("text/plain".into()));
        init.set("headers", Value::Object(headers));
        let Value::Object(response) =
            construct(&[Value::String("hello".into()), Value::Object(init)]).unwrap()
        else {
            panic!()
        };
        assert_eq!(response.get("status"), Some(Value::Number(201.0)));
        assert_eq!(response.get("ok"), Some(Value::Boolean(true)));
        assert_eq!(response.get("bodyUsed"), Some(Value::Boolean(false)));
        assert!(matches!(response.get("headers"), Some(Value::Object(_))));
    }

    #[test]
    fn constructor_rejects_invalid_status() {
        let init = Object::new();
        init.set("status", Value::Number(99.0));
        assert!(construct(&[Value::Null, Value::Object(init)]).is_err());
    }
}
