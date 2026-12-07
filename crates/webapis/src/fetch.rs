//! JavaScript `fetch` binding.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use js::{Function, HostFunction, JsError, JsResult, Object, Realm, Value};
use net::{
    CacheMode, CredentialsMode, FetchEnvironment, RedirectMode, Request, RequestController,
    RequestMode, ResponseType,
};

/// Request and response details captured for one JavaScript `fetch()` call.
///
/// Bodies are truncated to 32 KiB for inspection. Credential-bearing headers
/// and URL userinfo are redacted before these details leave the Web API layer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FetchRecord {
    /// Redacted request URL.
    pub url: String,
    /// HTTP method used by the request.
    pub method: String,
    /// Request headers visible to the Fetch API, with credentials redacted.
    pub request_headers: Vec<(String, String)>,
    /// Text request body when provided, truncated to 32 KiB.
    pub request_payload: Option<String>,
    /// Response status, or `None` if the request failed before a response.
    pub status: Option<u16>,
    /// Response reason phrase when available.
    pub status_text: Option<String>,
    /// Response headers exposed to the Fetch API, with credentials redacted.
    pub response_headers: Vec<(String, String)>,
    /// UTF-8 decoded response body preview, truncated to 32 KiB.
    pub response_payload: Option<String>,
    /// Total response body size in bytes, when a response body was read.
    pub response_size: Option<usize>,
    /// Elapsed request and body-read time in milliseconds.
    pub duration_ms: u64,
    /// Network or body-read error, if the request failed.
    pub failure: Option<String>,
}

/// Receives completed JavaScript `fetch()` request details.
///
/// Observers run synchronously on the calling page's script thread and should
/// enqueue work quickly rather than blocking.
pub type FetchObserver = Arc<dyn Fn(FetchRecord) + Send + Sync>;

const MAX_CAPTURED_BODY: usize = 32 * 1024;

fn preview(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(MAX_CAPTURED_BODY)]);
    Some(if bytes.len() > MAX_CAPTURED_BODY {
        format!("{text}\n… body truncated after {MAX_CAPTURED_BODY} bytes")
    } else {
        text.into_owned()
    })
}

fn redact_url(value: &str) -> String {
    let Ok(mut url) = net::Url::parse(value) else {
        return value.to_owned();
    };
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.to_string()
}

fn capture_headers(headers: &net::Headers) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(name, value)| {
            let value = if matches!(
                name.as_str().to_ascii_lowercase().as_str(),
                "authorization" | "proxy-authorization" | "cookie" | "set-cookie"
            ) {
                "[redacted]".to_owned()
            } else {
                value
            };
            (name.to_string(), value)
        })
        .collect()
}

/// JavaScript-facing `fetch` implementation.
///
/// The networking crate performs Fetch policy and transport work. The JS
/// engine currently has no native Promise, stream, or byte-sequence values, so
/// this binding exposes an immediately-settled thenable and a Response-shaped
/// object whose `text()` and `json()` methods consume a buffered body.
pub fn fetch(
    controller: &RequestController,
    base_url: Option<&str>,
    arguments: &[Value],
) -> JsResult<Value> {
    fetch_with_observer(controller, base_url, arguments, None, None)
}

fn fetch_with_observer(
    controller: &RequestController,
    base_url: Option<&str>,
    arguments: &[Value],
    observer: Option<&FetchObserver>,
    document_policy: Option<&net::DocumentPolicy>,
) -> JsResult<Value> {
    let Some(input) = arguments.first() else {
        return rejected("TypeError: fetch() requires a URL");
    };
    let mut request = match input {
        Value::String(url) => Request::get(url.clone()),
        Value::Object(source) => {
            let Some(Value::Function(snapshot)) = source.get("__fetch_init") else {
                return rejected("TypeError: fetch() input must be a URL string or Request");
            };
            let Value::Object(init) = snapshot.call(&[])? else {
                return rejected("TypeError: invalid Request input");
            };
            let Some(Value::String(url)) = init.get("url") else {
                return rejected("TypeError: invalid Request URL");
            };
            let mut request = Request::get(url);
            apply_init(&mut request, Some(&Value::Object(init)))?;
            request
        }
        _ => return rejected("TypeError: fetch() input must be a URL string or Request"),
    };
    if let Some(base_url) = base_url {
        let mut environment = FetchEnvironment::from_url(
            net::Url::parse(base_url)
                .map_err(|error| JsError::runtime(format!("invalid document URL: {error}")))?,
        )
        .map_err(|error| JsError::runtime(error.to_string()))?;
        environment.document_policy = document_policy.cloned();
        request.set_environment(environment);
    }
    request.set_initiator(net::InitiatorType::Fetch);
    apply_init(&mut request, arguments.get(1))?;

    let url = redact_url(request.url());
    let method = request.method().as_str().to_owned();
    let request_headers = capture_headers(request.headers());
    let request_payload = arguments
        .get(1)
        .and_then(|init| match init {
            Value::Object(init) => init.get("body"),
            _ => None,
        })
        .and_then(|body| match body {
            Value::String(body) => preview(body.as_bytes()),
            _ => None,
        })
        .or_else(|| {
            request
                .body()
                .and_then(|body| body.length())
                .map(|_| "[buffered body]".into())
        });
    let started = Instant::now();

    let runtime = tokio::runtime::Runtime::new()
        .map_err(|error| JsError::new(format!("unable to start network runtime: {error}")))?;
    let response = match runtime.block_on(controller.fetch(request)) {
        Ok(response) => response,
        Err(error) => {
            if let Some(observer) = observer {
                observer(FetchRecord {
                    url: redact_url(&url),
                    method,
                    request_headers,
                    request_payload,
                    status: None,
                    status_text: None,
                    response_headers: Vec::new(),
                    response_payload: None,
                    response_size: None,
                    duration_ms: started.elapsed().as_millis() as u64,
                    failure: Some(error.to_string()),
                });
            }
            return rejected(error.to_string());
        }
    };
    let net::Response {
        response_type,
        status,
        status_text,
        headers,
        url,
        redirected,
        body: response_body,
        ..
    } = response;
    let response_headers = capture_headers(&headers);
    let body = match runtime.block_on(response_body.bytes()) {
        Ok(body) => body,
        Err(error) => {
            if let Some(observer) = observer {
                observer(FetchRecord {
                    url,
                    method,
                    request_headers,
                    request_payload,
                    status: Some(status),
                    status_text: Some(status_text),
                    response_headers,
                    response_payload: None,
                    response_size: None,
                    duration_ms: started.elapsed().as_millis() as u64,
                    failure: Some(error.to_string()),
                });
            }
            return rejected(error.to_string());
        }
    };
    if let Some(observer) = observer {
        observer(FetchRecord {
            url: redact_url(&url),
            method,
            request_headers,
            request_payload,
            status: Some(status),
            status_text: Some(status_text.clone()),
            response_headers,
            response_payload: preview(&body),
            response_size: Some(body.len()),
            duration_ms: started.elapsed().as_millis() as u64,
            failure: None,
        });
    }
    Ok(fulfilled(Value::Object(response_object(
        response_type,
        status,
        status_text,
        headers,
        url,
        redirected,
        body,
    ))))
}

pub(crate) fn apply_init(request: &mut Request, init: Option<&Value>) -> JsResult<()> {
    let Some(Value::Object(init)) = init else {
        if init.is_some() {
            return Err(JsError::new("TypeError: fetch() init must be an object"));
        }
        return Ok(());
    };
    if let Some(value) = init.get("method") {
        let Value::String(method) = value else {
            return Err(JsError::new("TypeError: Request method must be a string"));
        };
        request
            .set_method(method)
            .map_err(|error| JsError::new(error.to_string()))?;
    }
    if let Some(value) = init.get("headers") {
        crate::request::apply_headers_init(request, &value)?;
    }
    if let Some(Value::String(body)) = init.get("body") {
        request
            .set_body(Some(net::Body::from_bytes(body.as_bytes().to_vec())))
            .map_err(|error| JsError::new(error.to_string()))?;
    }
    if let Some(value) = init.get("mode") {
        let Value::String(mode) = value else {
            return Err(JsError::new("TypeError: mode must be a string"));
        };
        let mode = match mode.as_str() {
            "same-origin" => RequestMode::SameOrigin,
            "no-cors" => RequestMode::NoCors,
            "navigate" => RequestMode::Navigate,
            "cors" => RequestMode::Cors,
            _ => return Err(JsError::new("TypeError: invalid request mode")),
        };
        request
            .set_mode(mode)
            .map_err(|error| JsError::new(error.to_string()))?;
    }
    if let Some(value) = init.get("credentials") {
        let Value::String(credentials) = value else {
            return Err(JsError::new("TypeError: credentials must be a string"));
        };
        request.set_credentials_mode(match credentials.as_str() {
            "omit" => CredentialsMode::Omit,
            "include" => CredentialsMode::Include,
            "same-origin" => CredentialsMode::SameOrigin,
            _ => return Err(JsError::new("TypeError: invalid credentials mode")),
        });
    }
    if let Some(value) = init.get("cache") {
        let Value::String(cache) = value else {
            return Err(JsError::new("TypeError: cache must be a string"));
        };
        request.set_cache_mode(match cache.as_str() {
            "default" => CacheMode::Default,
            "no-store" => CacheMode::NoStore,
            "reload" => CacheMode::Reload,
            "no-cache" => CacheMode::NoCache,
            "force-cache" => CacheMode::ForceCache,
            "only-if-cached" => CacheMode::OnlyIfCached,
            _ => return Err(JsError::new("TypeError: invalid cache mode")),
        });
        if cache == "only-if-cached" && request.mode() != RequestMode::SameOrigin {
            return Err(JsError::new(
                "TypeError: only-if-cached requires same-origin mode",
            ));
        }
    }
    if let Some(value) = init.get("redirect") {
        let Value::String(redirect) = value else {
            return Err(JsError::new("TypeError: redirect must be a string"));
        };
        request.set_redirect_mode(match redirect.as_str() {
            "error" => RedirectMode::Error,
            "manual" => RedirectMode::Manual,
            "follow" => RedirectMode::Follow,
            _ => return Err(JsError::new("TypeError: invalid redirect mode")),
        });
    }
    Ok(())
}

fn response_object(
    response_type: ResponseType,
    status: u16,
    status_text: String,
    response_headers: net::Headers,
    url: String,
    redirected: bool,
    body: Vec<u8>,
) -> Object {
    let object = Object::new();
    object.set("status", Value::Number(status as f64));
    object.set("statusText", Value::String(status_text));
    object.set("ok", Value::Boolean((200..=299).contains(&status)));
    object.set("url", Value::String(url));
    object.set("redirected", Value::Boolean(redirected));
    object.set(
        "type",
        Value::String(response_type_name(response_type).into()),
    );

    let headers = Object::new();
    for (name, value) in response_headers.iter() {
        headers.set(name.as_str(), Value::String(value));
    }
    let headers_for_get = headers.clone();
    headers.set_method(
        "get",
        Arc::new(move |arguments| {
            let Some(Value::String(name)) = arguments.first() else {
                return Ok(Value::Null);
            };
            Ok(headers_for_get
                .get(&name.to_ascii_lowercase())
                .unwrap_or(Value::Null))
        }),
    );
    object.set("headers", Value::Object(headers));

    let body = Arc::new(Mutex::new(Some(body)));
    let text_body = Arc::clone(&body);
    object.set_method(
        "text",
        Arc::new(move |_| {
            let bytes = text_body.lock().unwrap().take().unwrap_or_default();
            String::from_utf8(bytes)
                .map(|body| fulfilled(Value::String(body)))
                .map_err(|_| JsError::new("TypeError: response body is not valid UTF-8"))
        }),
    );
    let json_body = Arc::clone(&body);
    object.set_method(
        "json",
        Arc::new(move |_| {
            let bytes = json_body.lock().unwrap().take().unwrap_or_default();
            let text =
                String::from_utf8(bytes).map_err(|_| JsError::new("SyntaxError: invalid JSON"))?;
            let realm = Realm::new();
            realm.evaluate_script(&format!("({text})")).map(fulfilled)
        }),
    );
    object
}

fn response_type_name(response_type: ResponseType) -> &'static str {
    match response_type {
        ResponseType::Basic => "basic",
        ResponseType::Cors => "cors",
        ResponseType::Opaque => "opaque",
        ResponseType::OpaqueRedirect => "opaqueredirect",
        ResponseType::Error => "error",
    }
}

pub(crate) fn fulfilled(value: Value) -> Value {
    settled_thenable(Some(value), None)
}

pub(crate) fn rejected(message: impl Into<String>) -> JsResult<Value> {
    Ok(settled_thenable(None, Some(message.into())))
}

fn settled_thenable(value: Option<Value>, error: Option<String>) -> Value {
    let promise = Object::new();
    let then_value = value.clone();
    promise.set_method(
        "then",
        Arc::new(move |arguments| {
            if let (Some(Value::Function(callback)), Some(value)) =
                (arguments.first(), then_value.clone())
            {
                return callback.call(&[value]);
            }
            Ok(Value::Undefined)
        }),
    );
    promise.set_method(
        "catch",
        Arc::new(move |arguments| {
            if let (Some(Value::Function(callback)), Some(error)) =
                (arguments.first(), error.clone())
            {
                return callback.call(&[Value::String(error)]);
            }
            Ok(Value::Undefined)
        }),
    );
    Value::Object(promise)
}

/// Installs the Web API global `fetch` in a JavaScript realm.
pub fn register_fetch(realm: &mut Realm, controller: Arc<RequestController>) -> JsResult<()> {
    register_fetch_with_url(realm, controller, None)
}

/// Installs `fetch` with the document URL used to resolve relative inputs.
pub fn register_fetch_with_url(
    realm: &mut Realm,
    controller: Arc<RequestController>,
    base_url: Option<&str>,
) -> JsResult<()> {
    register_fetch_with_url_and_observer(realm, controller, base_url, None)
}

/// Installs `fetch` with the document URL and an optional DevTools observer.
pub fn register_fetch_with_url_and_observer(
    realm: &mut Realm,
    controller: Arc<RequestController>,
    base_url: Option<&str>,
    observer: Option<FetchObserver>,
) -> JsResult<()> {
    register_fetch_with_document_policy(realm, controller, base_url, observer, None)
}

/// Installs Fetch with trusted response policy owned by the current document.
///
/// The policy is captured by the host binding and cannot be overridden through
/// JavaScript Request/init values. Clones retain it across redirect processing.
pub fn register_fetch_with_document_policy(
    realm: &mut Realm,
    controller: Arc<RequestController>,
    base_url: Option<&str>,
    observer: Option<FetchObserver>,
    document_policy: Option<net::DocumentPolicy>,
) -> JsResult<()> {
    crate::request::register(realm, base_url)?;
    let base_url = base_url.map(str::to_owned);
    let function: HostFunction = Arc::new(move |arguments| {
        fetch_with_observer(
            controller.as_ref(),
            base_url.as_deref(),
            arguments,
            observer.as_ref(),
            document_policy.as_ref(),
        )
    });
    let window_function = Function::from_host("fetch", Arc::clone(&function));
    realm.register_global_function("fetch", function)?;
    if let Some(Value::Object(window)) = realm.registered_global_value("window") {
        window.set("fetch", Value::Function(window_function));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use net::{Config, RequestController};

    #[test]
    fn invalid_input_returns_a_rejected_thenable() {
        let controller = RequestController::builder(Config::default())
            .build()
            .unwrap();
        let Value::Object(promise) = fetch(&controller, None, &[Value::Boolean(true)]).unwrap()
        else {
            panic!("fetch should return a promise-like object");
        };
        assert!(matches!(promise.get("then"), Some(Value::Function(_))));
        assert!(matches!(promise.get("catch"), Some(Value::Function(_))));
    }

    #[test]
    fn request_init_applies_method_headers_and_body() {
        let mut request = Request::get("https://example.test/");
        let init = Object::new();
        init.set("method", Value::String("POST".into()));
        let headers = Object::new();
        headers.set("x-test", Value::String("yes".into()));
        init.set("headers", Value::Object(headers));
        init.set("body", Value::String("payload".into()));

        apply_init(&mut request, Some(&Value::Object(init))).unwrap();

        assert_eq!(request.method().as_str(), "POST");
        assert_eq!(request.headers().get("x-test").as_deref(), Some("yes"));
        assert_eq!(request.body().unwrap().length(), Some(7));
    }

    #[test]
    fn fetch_observer_reports_request_details_and_redacts_credentials_on_failure() {
        let controller = RequestController::builder(Config::default())
            .build()
            .unwrap();
        let records = Arc::new(Mutex::new(Vec::new()));
        let observed = Arc::clone(&records);
        let observer: FetchObserver = Arc::new(move |record| {
            observed.lock().unwrap().push(record);
        });
        let init = Object::new();
        init.set("method", Value::String("POST".into()));
        init.set("body", Value::String("{\"hello\":true}".into()));
        let headers = Object::new();
        headers.set("authorization", Value::String("secret".into()));
        headers.set("content-type", Value::String("application/json".into()));
        init.set("headers", Value::Object(headers));

        fetch_with_observer(
            &controller,
            None,
            &[
                Value::String("data:text/plain,hello".into()),
                Value::Object(init),
            ],
            Some(&observer),
            None,
        )
        .unwrap();

        let records = records.lock().unwrap();
        let record = records.first().expect("fetch should be reported");
        assert_eq!(record.method, "POST");
        assert_eq!(record.status, None);
        assert_eq!(record.request_payload.as_deref(), Some("{\"hello\":true}"));
        assert!(record.failure.is_some());
        assert!(record.response_payload.is_none());
        assert_eq!(
            record
                .request_headers
                .iter()
                .find(|(name, _)| name == "authorization")
                .map(|(_, value)| value.as_str()),
            Some("[redacted]")
        );
    }

    #[test]
    fn captured_url_and_body_previews_are_redacted_and_bounded() {
        assert_eq!(
            redact_url("https://user:secret@example.test/path"),
            "https://example.test/path"
        );
        let preview = preview(&vec![b'x'; MAX_CAPTURED_BODY + 1]).unwrap();
        assert!(preview.len() <= MAX_CAPTURED_BODY + 80);
        assert!(preview.ends_with("body truncated after 32768 bytes"));
    }

    #[test]
    fn only_if_cached_requires_same_origin_during_request_construction() {
        let mut request = Request::get("https://example.test/");
        let init = Object::new();
        init.set("cache", Value::String("only-if-cached".into()));

        let error = apply_init(&mut request, Some(&Value::Object(init))).unwrap_err();

        assert!(error.to_string().contains("TypeError"));

        let mut request = Request::get("https://example.test/");
        let init = Object::new();
        init.set("mode", Value::String("same-origin".into()));
        init.set("cache", Value::String("only-if-cached".into()));
        apply_init(&mut request, Some(&Value::Object(init))).unwrap();
    }

    #[test]
    fn registration_exposes_fetch_on_the_global_and_window() {
        let controller = Arc::new(
            RequestController::builder(Config::default())
                .build()
                .unwrap(),
        );
        let mut realm = Realm::new();
        crate::register_window(&mut realm).unwrap();
        register_fetch(&mut realm, controller).unwrap();

        assert!(realm.call_global("fetch", &[Value::Boolean(true)]).is_ok());
        let Some(Value::Object(window)) = realm.registered_global_value("window") else {
            panic!("window should be registered");
        };
        assert!(matches!(window.get("fetch"), Some(Value::Function(_))));
    }
}
