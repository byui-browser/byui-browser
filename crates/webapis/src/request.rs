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
        if let Some(value) = headers.get(&name) {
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

fn request_object(request: NetRequest) -> Object {
    let request = Arc::new(Mutex::new(request));
    let body_used = Arc::new(Mutex::new(false));
    let object = Object::new();
    let snapshot = |request: &Arc<Mutex<NetRequest>>| request.lock().unwrap();
    object.set("url", Value::String(snapshot(&request).url().to_owned()));
    object.set(
        "method",
        Value::String(snapshot(&request).method().to_string()),
    );
    object.set(
        "destination",
        Value::String(destination(snapshot(&request).destination()).into()),
    );
    object.set("referrer", Value::String("about:client".into()));
    object.set("referrerPolicy", Value::String("".into()));
    object.set(
        "mode",
        Value::String(mode(snapshot(&request).mode()).into()),
    );
    object.set(
        "credentials",
        Value::String(credentials(snapshot(&request).credentials_mode()).into()),
    );
    object.set(
        "cache",
        Value::String(cache(snapshot(&request).cache()).into()),
    );
    object.set(
        "redirect",
        Value::String(redirect(snapshot(&request).redirect()).into()),
    );
    object.set("integrity", Value::String(String::new().into()));
    object.set("keepalive", Value::Boolean(false));
    object.set("body", Value::Null);
    object.set(
        "headers",
        Value::Object(headers_object(Arc::clone(&request))),
    );

    let body_copy_request = Arc::clone(&request);
    object.set_method(
        "__body_copy",
        Arc::new(move |_| {
            let request = body_copy_request.lock().unwrap();
            let Some(body) = request.body() else {
                return Ok(Value::Null);
            };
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
    object.set_method(
        "bodyUsed",
        Arc::new({
            let body_used = Arc::clone(&body_used);
            move |_| Ok(Value::Boolean(*body_used.lock().unwrap()))
        }),
    );
    for (name, kind) in [
        ("text", 0),
        ("json", 1),
        ("arrayBuffer", 2),
        ("blob", 3),
        ("formData", 4),
    ] {
        let request = Arc::clone(&request);
        let used = Arc::clone(&body_used);
        object.set_method(
            name,
            Arc::new(move |_| consume(request.clone(), used.clone(), kind)),
        );
    }
    object
}

fn consume(request: Arc<Mutex<NetRequest>>, used: Arc<Mutex<bool>>, kind: u8) -> JsResult<Value> {
    let mut used_guard = used.lock().unwrap();
    if *used_guard {
        return rejected("TypeError: body is already used");
    }
    *used_guard = true;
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
        2 => Ok(fulfilled(Value::String(
            String::from_utf8_lossy(&bytes).into_owned(),
        ))),
        3 => Ok(fulfilled(Value::String(
            String::from_utf8_lossy(&bytes).into_owned(),
        ))),
        _ => Err(JsError::new(
            "TypeError: formData() is not supported for Request bodies",
        )),
    }
}

fn headers_object(request: Arc<Mutex<NetRequest>>) -> Object {
    let object = Object::new();
    for (name, value) in request.lock().unwrap().headers().iter() {
        object.set(name.as_str(), Value::String(value));
    }
    let request_for_get = Arc::clone(&request);
    object.set_method(
        "get",
        Arc::new(move |args| {
            let name = args.first().map_or_else(String::new, Value::to_string);
            Ok(request_for_get
                .lock()
                .unwrap()
                .headers()
                .get(&name)
                .map_or(Value::Null, Value::String))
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
