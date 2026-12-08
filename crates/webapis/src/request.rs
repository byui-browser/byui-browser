//! JavaScript Fetch `Request` binding.

use std::sync::{Arc, Mutex};

use js::{Function, JsError, JsResult, Object, Realm, Value};
use net::{CacheMode, CredentialsMode, RedirectMode, Request as NetRequest, RequestMode};

use crate::fetch::{apply_init, fulfilled, rejected};

/// Registers the JavaScript `Request` constructor and its `window` alias.
pub(crate) fn register(realm: &mut Realm, base_url: Option<&str>) -> JsResult<()> {
    let base_url = base_url.map(str::to_owned);
    let constructor = Function::from_host_constructor(
        "Request",
        Arc::new(|_| {
            Err(JsError::new(
                "TypeError: Request constructor requires 'new'",
            ))
        }),
        Arc::new(move |arguments| build(arguments, base_url.as_deref())),
    );
    let prototype = crate::interfaces::shared_prototype("Request");
    crate::interfaces::attach(&constructor, &prototype);
    crate::interfaces::declare_methods(
        &prototype,
        &["clone", "arrayBuffer", "blob", "formData", "json", "text"],
    );
    realm.register_global_value("Request", Value::Function(constructor.clone()))?;
    if let Some(Value::Object(window)) = realm.registered_global_value("window") {
        window.set("Request", Value::Function(constructor));
    }
    Ok(())
}

fn build(arguments: &[Value], base_url: Option<&str>) -> JsResult<Value> {
    let input = arguments
        .first()
        .ok_or_else(|| JsError::new("TypeError: Request constructor requires a URL or Request"))?;
    let (mut request, input_body) = match input {
        Value::String(url) => (NetRequest::get(resolve_url(url, base_url)?), None),
        Value::Object(source) => {
            let url = source
                .get("url")
                .filter(|value| matches!(value, Value::String(_)))
                .map(|value| value.to_string())
                .ok_or_else(|| JsError::new("TypeError: Request input must be a URL or Request"))?;
            let mut request = NetRequest::new(
                resolve_url(&url, base_url)?,
                source
                    .get("method")
                    .map_or_else(|| "GET".into(), |v| v.to_string()),
            )
            .map_err(|error| JsError::new(error.to_string()))?;
            if let Some(Value::Object(headers)) = source.get("headers") {
                copy_headers(&mut request, &headers)?;
            }
            let body = source
                .get("__body_copy")
                .and_then(|value| match value {
                    Value::Function(function) => Some(function.call(&[])),
                    _ => None,
                })
                .transpose()?;
            (request, body)
        }
        _ => {
            return Err(JsError::new(
                "TypeError: Request input must be a URL or Request",
            ));
        }
    };
    if let Some(Value::String(body)) = input_body {
        request
            .set_body(Some(net::Body::from_bytes(body.into_bytes())))
            .map_err(|error| JsError::new(error.to_string()))?;
    }
    apply_init(&mut request, arguments.get(1))?;
    Ok(Value::Object(request_object(request)))
}

fn resolve_url(url: &str, base_url: Option<&str>) -> JsResult<String> {
    if let Ok(parsed) = net::Url::parse(url) {
        return Ok(parsed.to_string());
    }
    let base = base_url.ok_or_else(|| JsError::new("TypeError: Invalid URL"))?;
    let base = net::Url::parse(base).map_err(|error| JsError::new(error.to_string()))?;
    base.join(url)
        .map(|url| url.to_string())
        .map_err(|error| JsError::new(format!("TypeError: Invalid URL: {error}")))
}

fn copy_headers(request: &mut NetRequest, headers: &Object) -> JsResult<()> {
    for name in headers.keys() {
        if matches!(
            name.as_str(),
            "append" | "set" | "delete" | "has" | "get" | "forEach"
        ) {
            continue;
        }
        if let Some(value) = headers.get(&name)
            && !matches!(value, Value::Null | Value::Undefined)
        {
            request
                .set_header(
                    net::HeaderName::try_from(name.as_str())
                        .map_err(|_| JsError::new("TypeError: invalid header name"))?,
                    net::HeaderValue::try_from(value.to_string())
                        .map_err(|_| JsError::new("TypeError: invalid header value"))?,
                )
                .map_err(|error| JsError::new(error.to_string()))?;
        }
    }
    Ok(())
}

/// Applies the supported `HeadersInit` forms to a network request.
pub(crate) fn apply_headers_init(request: &mut NetRequest, value: &Value) -> JsResult<()> {
    match value {
        Value::Object(headers) => copy_headers(request, headers),
        Value::Array(entries) => {
            let length = entries
                .get("length")
                .and_then(|value| match value {
                    Value::Number(value) => Some(value as usize),
                    _ => None,
                })
                .unwrap_or(0);
            for index in 0..length {
                let Some(Value::Array(pair)) = entries.get(&index.to_string()) else {
                    return Err(JsError::new("TypeError: header entries must be pairs"));
                };
                let name = pair
                    .get("0")
                    .ok_or_else(|| JsError::new("TypeError: header name is required"))?
                    .to_string();
                let value = pair
                    .get("1")
                    .ok_or_else(|| JsError::new("TypeError: header value is required"))?
                    .to_string();
                request
                    .set_header(
                        net::HeaderName::try_from(name.as_str())
                            .map_err(|_| JsError::new("TypeError: invalid header name"))?,
                        net::HeaderValue::try_from(value)
                            .map_err(|_| JsError::new("TypeError: invalid header value"))?,
                    )
                    .map_err(|error| JsError::new(error.to_string()))?;
            }
            Ok(())
        }
        _ => Err(JsError::new(
            "TypeError: headers must be an object or sequence",
        )),
    }
}

pub(crate) fn request_object(request: NetRequest) -> Object {
    let request = Arc::new(Mutex::new(request));
    let body_used = Arc::new(Mutex::new(false));
    let object = Object::new();
    let request_snapshot = request.lock().unwrap();
    object.set("url", Value::String(request_snapshot.url().to_owned()));
    object.set(
        "method",
        Value::String(request_snapshot.method().to_string()),
    );
    object.set(
        "destination",
        Value::String(destination(request_snapshot.destination()).into()),
    );
    object.set("referrer", Value::String("about:client".into()));
    object.set("referrerPolicy", Value::String("".into()));
    object.set("mode", Value::String(mode(request_snapshot.mode()).into()));
    object.set(
        "credentials",
        Value::String(credentials(request_snapshot.credentials_mode()).into()),
    );
    object.set(
        "cache",
        Value::String(cache(request_snapshot.cache()).into()),
    );
    object.set(
        "redirect",
        Value::String(redirect(request_snapshot.redirect()).into()),
    );
    object.set("integrity", Value::String(String::new()));
    object.set("keepalive", Value::Boolean(false));
    // The engine has no ReadableStream value. A non-null marker preserves the
    // observable distinction between a null body and a supported buffered body.
    object.set(
        "body",
        if request_snapshot.body().is_some() {
            Value::Object(Object::new())
        } else {
            Value::Null
        },
    );
    object.set(
        "headers",
        Value::Object(headers_object(Arc::clone(&request))),
    );

    let body_copy_request = Arc::clone(&request);
    let body_copy_used = Arc::clone(&body_used);
    object.set_method(
        "__body_copy",
        Arc::new(move |_| {
            if *body_copy_used.lock().unwrap() {
                return Err(JsError::new("TypeError: body is already used"));
            }
            let request = body_copy_request.lock().unwrap();
            if request.body().is_none() {
                return Ok(Value::Null);
            }
            let runtime =
                tokio::runtime::Runtime::new().map_err(|error| JsError::new(error.to_string()))?;
            let body = request
                .clone_body()
                .map_err(|error| JsError::new(error.to_string()))?
                .ok_or_else(|| JsError::new("body missing"))?;
            let bytes = runtime
                .block_on(body.bytes())
                .map_err(|error| JsError::new(error.to_string()))?;
            Ok(Value::String(String::from_utf8_lossy(&bytes).into_owned()))
        }),
    );
    let fetch_request = Arc::clone(&request);
    let fetch_used = Arc::clone(&body_used);
    object.set_method(
        "__fetch_init",
        Arc::new(move |_| {
            let mut request = fetch_request.lock().unwrap();
            let body = request
                .clone_body()
                .map_err(|error| JsError::new(error.to_string()))?;
            let body_bytes = if let Some(body) = body {
                let runtime = tokio::runtime::Runtime::new()
                    .map_err(|error| JsError::new(error.to_string()))?;
                Some(
                    runtime
                        .block_on(body.bytes())
                        .map_err(|error| JsError::new(error.to_string()))?,
                )
            } else {
                None
            };
            let snapshot = request_init_object(&request, body_bytes.as_deref())?;
            if body_bytes.is_some() {
                request
                    .set_body(None)
                    .map_err(|error| JsError::new(error.to_string()))?;
                *fetch_used.lock().unwrap() = true;
            }
            Ok(Value::Object(snapshot))
        }),
    );
    let clone_request = Arc::clone(&request);
    let clone_body_used = Arc::clone(&body_used);
    object.set_method(
        "clone",
        Arc::new(move |_| {
            if *clone_body_used.lock().unwrap() {
                return Err(JsError::new("TypeError: body is already used"));
            }
            let request = clone_request
                .lock()
                .unwrap()
                .try_clone()
                .map_err(|error| JsError::new(error.to_string()))?;
            Ok(Value::Object(request_object(request)))
        }),
    );
    let body_used_property = object.clone();
    object.set("bodyUsed", Value::Boolean(false));
    for (name, kind) in [
        ("text", 0),
        ("json", 1),
        ("arrayBuffer", 2),
        ("blob", 3),
        ("formData", 4),
    ] {
        let request = Arc::clone(&request);
        let used = Arc::clone(&body_used);
        let property = body_used_property.clone();
        object.set_method(
            name,
            Arc::new(move |_| consume(request.clone(), used.clone(), property.clone(), kind)),
        );
    }
    crate::interfaces::adopt(&object, &crate::interfaces::shared_prototype("Request"));
    object
}

fn consume(
    request: Arc<Mutex<NetRequest>>,
    used: Arc<Mutex<bool>>,
    object: Object,
    kind: u8,
) -> JsResult<Value> {
    if kind == 4 {
        return rejected(
            "TypeError: formData() is unsupported without a JavaScript FormData value",
        );
    }
    let mut used_guard = used.lock().unwrap();
    if *used_guard {
        return rejected("TypeError: body is already used");
    }
    *used_guard = true;
    object.set("bodyUsed", Value::Boolean(true));
    let mut request = request.lock().unwrap();
    let body = request.clone_body().ok().flatten();
    request
        .set_body(None)
        .map_err(|error| JsError::new(error.to_string()))?;
    drop(request);
    let runtime =
        tokio::runtime::Runtime::new().map_err(|error| JsError::new(error.to_string()))?;
    let bytes = match body {
        Some(body) => runtime
            .block_on(body.bytes())
            .map_err(|error| JsError::new(error.to_string()))?,
        None => Vec::new(),
    };
    match kind {
        0 => Ok(fulfilled(Value::String(
            String::from_utf8_lossy(&bytes).into_owned(),
        ))),
        1 => Ok(fulfilled(Realm::new().evaluate_script(&format!(
            "({})",
            String::from_utf8_lossy(&bytes)
        ))?)),
        2 => Ok(fulfilled(byte_array(&bytes))),
        3 => Ok(fulfilled(blob_object(&bytes))),
        _ => unreachable!(),
    }
}

fn byte_array(bytes: &[u8]) -> Value {
    let array = Object::new();
    for (index, byte) in bytes.iter().enumerate() {
        array.set(index.to_string(), Value::Number(f64::from(*byte)));
    }
    array.set("length", Value::Number(bytes.len() as f64));
    Value::Array(array)
}

fn blob_object(bytes: &[u8]) -> Value {
    let blob = Object::new();
    blob.set_read_only("size", Value::Number(bytes.len() as f64));
    blob.set_read_only("type", Value::String(String::new()));
    Value::Object(blob)
}

fn request_init_object(request: &NetRequest, body: Option<&[u8]>) -> JsResult<Object> {
    let init = Object::new();
    init.set("method", Value::String(request.method().to_string()));
    init.set(
        "headers",
        Value::Object(headers_object_from_snapshot(request.headers())),
    );
    init.set("mode", Value::String(mode(request.mode()).into()));
    init.set(
        "credentials",
        Value::String(credentials(request.credentials_mode()).into()),
    );
    init.set("cache", Value::String(cache(request.cache()).into()));
    init.set(
        "redirect",
        Value::String(redirect(request.redirect()).into()),
    );
    if let Some(body) = body {
        init.set(
            "body",
            Value::String(String::from_utf8_lossy(body).into_owned()),
        );
    }
    init.set("url", Value::String(request.url().to_owned()));
    Ok(init)
}

fn headers_object_from_snapshot(headers: &net::Headers) -> Object {
    let object = Object::new();
    for (name, value) in headers.iter() {
        object.set(name.as_str(), Value::String(value));
    }
    object
}

fn headers_object(request: Arc<Mutex<NetRequest>>) -> Object {
    let object = headers_object_from_snapshot(request.lock().unwrap().headers());
    let get_request = Arc::clone(&request);
    object.set_method(
        "get",
        Arc::new(move |args| {
            let name = args.first().map_or_else(String::new, Value::to_string);
            Ok(get_request
                .lock()
                .unwrap()
                .headers()
                .get(&name)
                .map_or(Value::Null, Value::String))
        }),
    );
    let has_request = Arc::clone(&request);
    object.set_method(
        "has",
        Arc::new(move |args| {
            let name = args.first().map_or_else(String::new, Value::to_string);
            Ok(Value::Boolean(
                has_request.lock().unwrap().headers().has(&name),
            ))
        }),
    );
    for (name, operation) in [("append", 0), ("set", 1), ("delete", 2)] {
        let request = Arc::clone(&request);
        let object_for_property = object.clone();
        object.set_method(
            name,
            Arc::new(move |args| {
                let header_name = args.first().map_or_else(String::new, Value::to_string);
                let mut request = request.lock().unwrap();
                if operation == 2 {
                    request
                        .delete_header(&header_name)
                        .map_err(|error| JsError::new(error.to_string()))?;
                    object_for_property.set(&header_name, Value::Null);
                } else {
                    let value = args
                        .get(1)
                        .ok_or_else(|| JsError::new("TypeError: header value is required"))?
                        .to_string();
                    if operation == 0 {
                        request
                            .append_header(
                                net::HeaderName::try_from(header_name.as_str())
                                    .map_err(|_| JsError::new("TypeError: invalid header name"))?,
                                net::HeaderValue::try_from(value.clone())
                                    .map_err(|_| JsError::new("TypeError: invalid header value"))?,
                            )
                            .map_err(|error| JsError::new(error.to_string()))?;
                    } else {
                        request
                            .set_header(
                                net::HeaderName::try_from(header_name.as_str())
                                    .map_err(|_| JsError::new("TypeError: invalid header name"))?,
                                net::HeaderValue::try_from(value.clone())
                                    .map_err(|_| JsError::new("TypeError: invalid header value"))?,
                            )
                            .map_err(|error| JsError::new(error.to_string()))?;
                    }
                    let current_value = request
                        .headers()
                        .get(&header_name)
                        .unwrap_or_else(|| value.clone());
                    object_for_property.set(header_name, Value::String(current_value));
                }
                Ok(Value::Undefined)
            }),
        );
    }
    let for_each_request = Arc::clone(&request);
    let for_each_object = object.clone();
    object.set_method(
        "forEach",
        Arc::new(move |args| {
            let Some(Value::Function(callback)) = args.first() else {
                return Err(JsError::new("TypeError: callback is required"));
            };
            for (name, value) in for_each_request.lock().unwrap().headers().iter() {
                callback.call(&[
                    Value::String(value.clone()),
                    Value::String(name.to_string()),
                    Value::Object(for_each_object.clone()),
                ])?;
            }
            Ok(Value::Undefined)
        }),
    );
    object
}

fn mode(mode: RequestMode) -> &'static str {
    match mode {
        RequestMode::SameOrigin => "same-origin",
        RequestMode::NoCors => "no-cors",
        RequestMode::Navigate => "navigate",
        RequestMode::Cors => "cors",
    }
}
fn credentials(mode: CredentialsMode) -> &'static str {
    match mode {
        CredentialsMode::Omit => "omit",
        CredentialsMode::Include => "include",
        CredentialsMode::SameOrigin => "same-origin",
    }
}
fn cache(mode: CacheMode) -> &'static str {
    match mode {
        CacheMode::Default => "default",
        CacheMode::NoStore => "no-store",
        CacheMode::Reload => "reload",
        CacheMode::NoCache => "no-cache",
        CacheMode::ForceCache => "force-cache",
        CacheMode::OnlyIfCached => "only-if-cached",
    }
}
fn redirect(mode: RedirectMode) -> &'static str {
    match mode {
        RedirectMode::Follow => "follow",
        RedirectMode::Error => "error",
        RedirectMode::Manual => "manual",
    }
}
fn destination(_destination: net::RequestDestination) -> &'static str {
    ""
}
