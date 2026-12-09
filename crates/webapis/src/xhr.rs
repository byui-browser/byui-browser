//! `XMLHttpRequest` and `navigator.sendBeacon()`, built on the same
//! [`RequestController`] and Fetch policy plumbing as `fetch()`.
//!
//! Asynchronous requests are queued with the Window's `setTimeout(..., 0)`,
//! so the network request runs, and `readystatechange`/`load`/`error`/
//! `loadend` fire, when the browser next runs timers, after the calling
//! script has finished. Without a `setTimeout` global (bare realms) they run
//! during `send()`. Synchronous requests (`open(method, url, false)`) block
//! in `send()` and fire their events before it returns.
//!
//! Limitations:
//! - Response bodies are buffered whole and decoded as UTF-8; progress
//!   events fire once, with the final sizes. `responseType` is stored but
//!   `response` is always the response text, as for "" and "text".
//! - `upload` is an inert object, `timeout` is stored but not enforced, and
//!   `abort()` cannot cancel a request already running: it only suppresses
//!   the events of a queued one.
//! - Request bodies are sent as strings (`ToString` of the argument), except
//!   `FormData`, `Blob`/`File`, and `URLSearchParams`, which are serialized
//!   with their natural bytes and `Content-Type`.
//! - `sendBeacon()` queues a `POST` the same way and always returns `true`
//!   for a parsable URL; its outcome is not reported to the page.

use std::sync::{Arc, Mutex};

use js::{Function, JsError, JsResult, Object, Realm, ScriptEvaluator, Value};
use net::{FetchEnvironment, Request, RequestController};

use crate::event::{EventTarget, EventTargetRef, dispatch_event_target, event_object};
use crate::event_handler::{HandlerContext, define_handlers};

/// Event handler names exposed by `XMLHttpRequest` (`XMLHttpRequestEventTarget`
/// plus `onreadystatechange`).
const XHR_HANDLERS: &[&str] = &[
    "readystatechange",
    "loadstart",
    "progress",
    "abort",
    "error",
    "load",
    "timeout",
    "loadend",
];

/// Network access shared by every request made from one realm.
#[derive(Clone)]
struct Network {
    controller: Arc<RequestController>,
    base_url: Option<String>,
    document_policy: Option<net::DocumentPolicy>,
}

/// A completed HTTP response.
struct Completed {
    status: u16,
    status_text: String,
    headers: Vec<(String, String)>,
    url: String,
    body: Vec<u8>,
}

impl Network {
    /// Resolves `url` against the document URL.
    fn resolve(&self, url: &str) -> Result<String, String> {
        match &self.base_url {
            Some(base) => net::Url::parse(base)
                .and_then(|base| base.join(url))
                .map(|url| url.to_string())
                .map_err(|error| error.to_string()),
            None => net::Url::parse(url)
                .map(|url| url.to_string())
                .map_err(|error| error.to_string()),
        }
    }

    /// Performs one request synchronously on the calling thread.
    fn perform(
        &self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: Option<Vec<u8>>,
    ) -> Result<Completed, String> {
        let mut request = Request::get(url);
        if let Some(base_url) = &self.base_url {
            let mut environment = net::Url::parse(base_url)
                .map_err(|error| error.to_string())
                .and_then(|url| {
                    FetchEnvironment::from_url(url).map_err(|error| error.to_string())
                })?;
            environment.document_policy = self.document_policy.clone();
            request.set_environment(environment);
        }
        let init = Object::new();
        init.set("method", Value::String(method.to_owned()));
        let header_object = Object::new();
        for (name, value) in headers {
            header_object.set(name.clone(), Value::String(value.clone()));
        }
        init.set("headers", Value::Object(header_object));
        crate::fetch::apply_init(&mut request, Some(&Value::Object(init)))
            .map_err(|error| error.to_string())?;
        if let Some(body) = body
            && !matches!(method, "GET" | "HEAD")
        {
            request
                .set_body(Some(net::Body::from_bytes(body)))
                .map_err(|error| error.to_string())?;
        }
        let runtime = tokio::runtime::Runtime::new()
            .map_err(|error| format!("unable to start network runtime: {error}"))?;
        let response = runtime
            .block_on(self.controller.fetch(request))
            .map_err(|error| error.to_string())?;
        let status = response.status;
        let status_text = response.status_text.clone();
        let headers = response
            .headers
            .iter()
            .map(|(name, value)| (name.to_string(), value))
            .collect();
        let url = response.url.clone();
        let body = runtime
            .block_on(response.body.bytes())
            .map_err(|error| error.to_string())?
            .to_vec();
        Ok(Completed {
            status,
            status_text,
            headers,
            url,
            body,
        })
    }
}

/// Mutable per-request state behind one `XMLHttpRequest` object.
#[derive(Default)]
struct XhrState {
    method: String,
    url: String,
    asynchronous: bool,
    request_headers: Vec<(String, String)>,
    response_headers: Vec<(String, String)>,
    sent: bool,
    /// Incremented by `open()` and `abort()`, so a queued request whose
    /// generation is stale does not deliver its result.
    generation: u64,
}

/// Registers `XMLHttpRequest` and `navigator.sendBeacon()` in `realm`.
pub(crate) fn register(
    realm: &mut Realm,
    controller: Arc<RequestController>,
    base_url: Option<&str>,
    document_policy: Option<net::DocumentPolicy>,
) -> JsResult<()> {
    let network = Network {
        controller,
        base_url: base_url.map(str::to_owned),
        document_policy,
    };
    let set_timeout = match realm.registered_global_value("setTimeout") {
        Some(Value::Function(set_timeout)) => Some(set_timeout),
        _ => None,
    };
    let evaluator = realm.script_evaluator();
    let event_target = crate::node::event_target_prototype(realm)?;
    let (event_target_constructor, xhr_event_target) =
        crate::interfaces::define("XMLHttpRequestEventTarget", Some(&event_target), None);
    crate::interfaces::expose(
        realm,
        "XMLHttpRequestEventTarget",
        Value::Function(event_target_constructor),
    )?;
    let prototype = Object::with_prototype(Some(xhr_event_target));
    let constructor_network = network.clone();
    let constructor_timeout = set_timeout.clone();
    let constructor_prototype = prototype.clone();
    let construct: js::HostFunction = Arc::new(move |_| {
        let request = new_request(
            &constructor_network,
            constructor_timeout.clone(),
            evaluator.clone(),
        );
        crate::interfaces::adopt(&request, &constructor_prototype);
        Ok(Value::Object(request))
    });
    let constructor = Function::from_host_constructor(
        "XMLHttpRequest",
        Arc::new(|_| {
            Err(JsError::new(
                "TypeError: XMLHttpRequest constructor requires 'new'",
            ))
        }),
        construct,
    );
    crate::interfaces::attach(&constructor, &prototype);
    crate::interfaces::declare_methods(
        &prototype,
        &[
            "open",
            "send",
            "abort",
            "setRequestHeader",
            "getResponseHeader",
            "getAllResponseHeaders",
            "overrideMimeType",
        ],
    );
    for (name, value) in [
        ("UNSENT", 0.0),
        ("OPENED", 1.0),
        ("HEADERS_RECEIVED", 2.0),
        ("LOADING", 3.0),
        ("DONE", 4.0),
    ] {
        constructor.set_own_property(name, Value::Number(value));
        prototype.set_read_only(name, Value::Number(value));
    }
    realm.register_global_value("XMLHttpRequest", Value::Function(constructor.clone()))?;
    let window = match realm.registered_global_value("window") {
        Some(Value::Object(window)) => Some(window),
        _ => None,
    };
    if let Some(window) = &window {
        window.set("XMLHttpRequest", Value::Function(constructor));
    }
    let navigator = match realm.registered_global_value("navigator") {
        Some(Value::Object(navigator)) => Some(navigator),
        _ => window
            .as_ref()
            .and_then(|window| match window.get("navigator") {
                Some(Value::Object(navigator)) => Some(navigator),
                _ => None,
            }),
    };
    if let Some(navigator) = navigator {
        navigator.set_method(
            "sendBeacon",
            Arc::new(move |arguments| send_beacon(&network, set_timeout.as_ref(), arguments)),
        );
    }
    Ok(())
}

/// Implements `navigator.sendBeacon(url, data)`.
fn send_beacon(
    network: &Network,
    set_timeout: Option<&Function>,
    arguments: &[Value],
) -> JsResult<Value> {
    let Some(url) = arguments.first() else {
        return Err(JsError::new(
            "TypeError: navigator.sendBeacon() requires a URL",
        ));
    };
    let url = network
        .resolve(&url.to_string())
        .map_err(|error| JsError::new(format!("TypeError: invalid beacon URL: {error}")))?;
    let body = match arguments.get(1) {
        None | Some(Value::Undefined | Value::Null) => None,
        Some(value) => Some(
            crate::form_data::encode_body(value)
                .map_or_else(|| value.to_string().into_bytes(), |(bytes, _)| bytes),
        ),
    };
    let network = network.clone();
    let task = move || {
        if let Err(error) = network.perform("POST", &url, &[], body.clone()) {
            log::debug!("sendBeacon to {url} failed: {error}");
        }
    };
    queue(set_timeout, task)?;
    Ok(Value::Boolean(true))
}

/// Runs `task` from a zero-delay timer, or immediately without timers.
pub(crate) fn queue(
    set_timeout: Option<&Function>,
    task: impl Fn() + Send + Sync + 'static,
) -> JsResult<()> {
    match set_timeout {
        Some(set_timeout) => {
            let callback = Function::from_host(
                "xhrTask",
                Arc::new(move |_| {
                    task();
                    Ok(Value::Undefined)
                }),
            );
            set_timeout.call(&[Value::Function(callback), Value::Number(0.0)])?;
        }
        None => task(),
    }
    Ok(())
}

/// Creates one `XMLHttpRequest` object.
fn new_request(
    network: &Network,
    set_timeout: Option<Function>,
    evaluator: ScriptEvaluator,
) -> Object {
    let object = Object::new();
    let state = Arc::new(Mutex::new(XhrState::default()));
    let target: EventTargetRef = Arc::new(Mutex::new(EventTarget::default()));
    target.lock().unwrap().evaluator = Some(evaluator.clone());
    define_handlers(
        &object,
        &HandlerContext::new(Arc::clone(&target), Some(evaluator)),
        XHR_HANDLERS,
    );
    reset_response(&object, 0.0);
    object.set("responseType", Value::String(String::new()));
    object.set("timeout", Value::Number(0.0));
    object.set("withCredentials", Value::Boolean(false));
    let upload = Object::new();
    upload.set_method("addEventListener", Arc::new(|_| Ok(Value::Undefined)));
    upload.set_method("removeEventListener", Arc::new(|_| Ok(Value::Undefined)));
    object.set("upload", Value::Object(upload));
    for (name, value) in [
        ("UNSENT", 0.0),
        ("OPENED", 1.0),
        ("HEADERS_RECEIVED", 2.0),
        ("LOADING", 3.0),
        ("DONE", 4.0),
    ] {
        object.set(name, Value::Number(value));
    }

    let add_target = Arc::clone(&target);
    object.set_method(
        "addEventListener",
        Arc::new(move |arguments| {
            crate::event::add_event_listener_to_target(&add_target, arguments, "XMLHttpRequest")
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

    let open_state = Arc::clone(&state);
    let open_object = object.downgrade();
    let open_target = Arc::clone(&target);
    let open_network = network.clone();
    object.set_method(
        "open",
        Arc::new(move |arguments| {
            let [method, url, rest @ ..] = arguments else {
                return Err(JsError::new(
                    "TypeError: XMLHttpRequest.open() requires a method and URL",
                ));
            };
            let method = method.to_string().to_ascii_uppercase();
            let url = open_network
                .resolve(&url.to_string())
                .map_err(|error| JsError::new(format!("SyntaxError: invalid URL: {error}")))?;
            let asynchronous = !matches!(rest.first(), Some(Value::Boolean(false)));
            {
                let mut state = open_state.lock().unwrap();
                state.method = method;
                state.url = url;
                state.asynchronous = asynchronous;
                state.request_headers.clear();
                state.response_headers.clear();
                state.sent = false;
                state.generation += 1;
            }
            if let Some(object) = open_object.upgrade() {
                reset_response(&object, 1.0);
                fire(&open_target, &object, "readystatechange", None);
            }
            Ok(Value::Undefined)
        }),
    );

    let header_state = Arc::clone(&state);
    object.set_method(
        "setRequestHeader",
        Arc::new(move |arguments| {
            let [name, value, ..] = arguments else {
                return Err(JsError::new(
                    "TypeError: setRequestHeader() requires a name and value",
                ));
            };
            let mut state = header_state.lock().unwrap();
            if state.method.is_empty() || state.sent {
                return Err(JsError::new(
                    "InvalidStateError: setRequestHeader() requires an open, unsent request",
                ));
            }
            let name = name.to_string();
            let value = value.to_string();
            match state
                .request_headers
                .iter_mut()
                .find(|(existing, _)| existing.eq_ignore_ascii_case(&name))
            {
                Some((_, existing)) => {
                    existing.push_str(", ");
                    existing.push_str(&value);
                }
                None => state.request_headers.push((name, value)),
            }
            Ok(Value::Undefined)
        }),
    );

    let get_header_state = Arc::clone(&state);
    object.set_method(
        "getResponseHeader",
        Arc::new(move |arguments| {
            let name = arguments.first().map(Value::to_string).unwrap_or_default();
            let state = get_header_state.lock().unwrap();
            let values: Vec<&str> = state
                .response_headers
                .iter()
                .filter(|(header, _)| header.eq_ignore_ascii_case(&name))
                .map(|(_, value)| value.as_str())
                .collect();
            Ok(if values.is_empty() {
                Value::Null
            } else {
                Value::String(values.join(", "))
            })
        }),
    );
    let all_headers_state = Arc::clone(&state);
    object.set_method(
        "getAllResponseHeaders",
        Arc::new(move |_| {
            let state = all_headers_state.lock().unwrap();
            Ok(Value::String(
                state
                    .response_headers
                    .iter()
                    .map(|(name, value)| format!("{}: {value}\r\n", name.to_ascii_lowercase()))
                    .collect(),
            ))
        }),
    );
    object.set_method("overrideMimeType", Arc::new(|_| Ok(Value::Undefined)));

    let abort_state = Arc::clone(&state);
    let abort_object = object.downgrade();
    let abort_target = Arc::clone(&target);
    object.set_method(
        "abort",
        Arc::new(move |_| {
            let was_sent = {
                let mut state = abort_state.lock().unwrap();
                state.generation += 1;
                std::mem::replace(&mut state.sent, false)
            };
            if let Some(object) = abort_object.upgrade()
                && was_sent
            {
                reset_response(&object, 4.0);
                fire(&abort_target, &object, "readystatechange", None);
                fire(&abort_target, &object, "abort", Some(0));
                fire(&abort_target, &object, "loadend", Some(0));
                object.set("readyState", Value::Number(0.0));
            }
            Ok(Value::Undefined)
        }),
    );

    let send_state = Arc::clone(&state);
    let send_object = object.downgrade();
    let send_target = Arc::clone(&target);
    let send_network = network.clone();
    object.set_method(
        "send",
        Arc::new(move |arguments| {
            let encoded = arguments.first().and_then(crate::form_data::encode_body);
            let (method, url, mut headers, asynchronous, generation) = {
                let mut state = send_state.lock().unwrap();
                if state.method.is_empty() || state.sent {
                    return Err(JsError::new(
                        "InvalidStateError: send() requires an open, unsent request",
                    ));
                }
                state.sent = true;
                (
                    state.method.clone(),
                    state.url.clone(),
                    state.request_headers.clone(),
                    state.asynchronous,
                    state.generation,
                )
            };
            let body = match (arguments.first(), encoded) {
                (None | Some(Value::Undefined | Value::Null), _) => None,
                (_, Some((bytes, content_type))) => {
                    if let Some(content_type) = content_type
                        && !headers
                            .iter()
                            .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
                    {
                        headers.push(("Content-Type".to_owned(), content_type));
                    }
                    Some(bytes)
                }
                (Some(value), None) => Some(value.to_string().into_bytes()),
            };
            let Some(object) = send_object.upgrade() else {
                return Ok(Value::Undefined);
            };
            if asynchronous {
                fire(&send_target, &object, "loadstart", Some(0));
            }
            let task_state = Arc::clone(&send_state);
            let task_object = object.downgrade();
            let task_target = Arc::clone(&send_target);
            let task_network = send_network.clone();
            let task = move || {
                if task_state.lock().unwrap().generation != generation {
                    return;
                }
                let result = task_network.perform(&method, &url, &headers, body.clone());
                let Some(object) = task_object.upgrade() else {
                    return;
                };
                {
                    let mut state = task_state.lock().unwrap();
                    if state.generation != generation {
                        return;
                    }
                    state.sent = false;
                    if let Ok(response) = &result {
                        state.response_headers = response.headers.clone();
                    }
                }
                deliver(&task_target, &object, result);
            };
            if asynchronous {
                queue(set_timeout.as_ref(), task)?;
            } else {
                task();
            }
            Ok(Value::Undefined)
        }),
    );
    object
}

/// Resets the response members for `readyState`.
fn reset_response(object: &Object, ready_state: f64) {
    object.set("readyState", Value::Number(ready_state));
    object.set("status", Value::Number(0.0));
    object.set("statusText", Value::String(String::new()));
    object.set("responseText", Value::String(String::new()));
    object.set("response", Value::String(String::new()));
    object.set("responseURL", Value::String(String::new()));
    object.set("responseXML", Value::Null);
}

/// Publishes a finished request and fires its completion events.
fn deliver(target: &EventTargetRef, object: &Object, result: Result<Completed, String>) {
    match result {
        Ok(response) => {
            let text = String::from_utf8_lossy(&response.body).into_owned();
            let size = response.body.len();
            object.set("status", Value::Number(f64::from(response.status)));
            object.set("statusText", Value::String(response.status_text));
            object.set("responseURL", Value::String(response.url));
            object.set("readyState", Value::Number(2.0));
            fire(target, object, "readystatechange", None);
            object.set("readyState", Value::Number(3.0));
            object.set("responseText", Value::String(text.clone()));
            object.set("response", Value::String(text));
            fire(target, object, "readystatechange", None);
            fire(target, object, "progress", Some(size));
            object.set("readyState", Value::Number(4.0));
            fire(target, object, "readystatechange", None);
            fire(target, object, "load", Some(size));
            fire(target, object, "loadend", Some(size));
        }
        Err(error) => {
            log::debug!("XMLHttpRequest failed: {error}");
            object.set("readyState", Value::Number(4.0));
            fire(target, object, "readystatechange", None);
            fire(target, object, "error", Some(0));
            fire(target, object, "loadend", Some(0));
        }
    }
}

/// Dispatches an event of `event_type` at the request; `progress` events
/// carry `loaded`/`total` byte counts.
fn fire(target: &EventTargetRef, object: &Object, event_type: &str, progress: Option<usize>) {
    let event = event_object(event_type.to_owned(), false, false);
    if let Some(size) = progress {
        event.set("loaded", Value::Number(size as f64));
        event.set("total", Value::Number(size as f64));
        event.set("lengthComputable", Value::Boolean(size > 0));
    }
    if let Err(error) = dispatch_event_target(target, object, &[Value::Object(event)]) {
        log::warn!("XMLHttpRequest {event_type} dispatch failed: {error}");
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use js::{Realm, Value};
    use net::{Config, RequestController};

    fn realm() -> Realm {
        let controller = Arc::new(
            RequestController::builder(Config::default())
                .build()
                .unwrap(),
        );
        let mut realm = Realm::new();
        crate::register_window_with_url(&mut realm, "https://example.test/").unwrap();
        crate::register_fetch_with_url(&mut realm, controller, Some("https://example.test/"))
            .unwrap();
        realm
    }

    #[test]
    fn synchronous_failed_request_reports_error_during_send() {
        let realm = realm();
        assert_eq!(
            realm.evaluate_script(
                "var log = ''; var x = new XMLHttpRequest();\
                 x.onreadystatechange = function () { log += this.readyState; };\
                 x.addEventListener('error', function () { log += ':error'; });\
                 x.onloadend = function (event) { log += ':' + event.type; };\
                 x.open('GET', 'data:text/plain,hello', false); x.send();\
                 log + ',' + x.status + ',' + typeof XMLHttpRequest + ',' + XMLHttpRequest.DONE"
            ),
            Ok(Value::String("14:error:loadend,0,function,4".into()))
        );
    }

    #[test]
    fn asynchronous_request_waits_for_timers() {
        let realm = realm();
        assert_eq!(
            realm.evaluate_script(
                "var done = ''; var x = new XMLHttpRequest(); x.open('GET', 'data:,hi');\
                 x.setRequestHeader('X-A', 'b'); x.onerror = function () { done = 'error'; };\
                 x.send(); x.readyState + ':' + done"
            ),
            Ok(Value::String("1:".into()))
        );
        let Some(Value::Object(window)) = realm.registered_global_value("window") else {
            panic!("window should be registered");
        };
        crate::run_window_timers(&window).unwrap();
        assert_eq!(
            realm.evaluate_script("x.readyState + ':' + done"),
            Ok(Value::String("4:error".into()))
        );
    }

    #[test]
    fn send_beacon_returns_true() {
        let realm = realm();
        assert_eq!(
            realm.evaluate_script("navigator.sendBeacon('/log', 'x')"),
            Ok(Value::Boolean(true))
        );
    }
}
