//! DOM event construction, listener registration, and dispatch.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use html::NodeID;
use js::{JsError, JsResult, Object, ScriptEvaluator, Value};

use crate::document::Document;
use crate::element::{Element, element_object};

#[derive(Debug, Clone)]
struct EventListener {
    event_type: String,
    callback: Value,
    capture: bool,
    passive: Option<bool>,
    once: bool,
    signal: Option<Object>,
}

#[derive(Debug, Default)]
pub(crate) struct EventTarget {
    listeners: Vec<EventListener>,
    pub(crate) evaluator: Option<ScriptEvaluator>,
    /// Event handler values keyed by event type (see `event_handler`): a
    /// callable value, `Null` when cleared, or the uncompiled source of a
    /// content attribute.
    pub(crate) handlers: HashMap<String, Value>,
}

pub(crate) type EventTargetRef = Arc<Mutex<EventTarget>>;

impl EventTarget {
    fn listeners(&self) -> &[EventListener] {
        &self.listeners
    }

    fn listeners_mut(&mut self) -> &mut Vec<EventListener> {
        &mut self.listeners
    }

    /// Appends the bubble-phase listener that runs an event handler.
    pub(crate) fn push_handler_listener(&mut self, event_type: &str, listener: js::Function) {
        self.listeners.push(EventListener {
            event_type: event_type.to_owned(),
            callback: Value::Function(listener),
            capture: false,
            passive: None,
            once: false,
            signal: None,
        });
    }
}

pub(crate) fn lock_event_target(target: &Mutex<EventTarget>) -> MutexGuard<'_, EventTarget> {
    target.lock().unwrap_or_else(PoisonError::into_inner)
}

fn event_evaluator(target: &EventTargetRef) -> Option<ScriptEvaluator> {
    lock_event_target(target).evaluator.clone()
}

fn javascript_truthy(value: &Value) -> bool {
    match value {
        Value::Undefined | Value::Null => false,
        Value::Boolean(value) => *value,
        Value::Number(value) => *value != 0.0 && !value.is_nan(),
        Value::String(value) => !value.is_empty(),
        Value::Function(_) | Value::Object(_) | Value::Array(_) => true,
    }
}

fn event_listener_options(options: Option<&Value>) -> (bool, Option<bool>, bool, Option<Object>) {
    match options {
        Some(Value::Boolean(capture)) => (*capture, None, false, None),
        Some(Value::Object(options)) => {
            let capture = options
                .get("capture")
                .is_some_and(|value| javascript_truthy(&value));
            let passive = options
                .get("passive")
                .map(|value| javascript_truthy(&value));
            let once = options
                .get("once")
                .is_some_and(|value| javascript_truthy(&value));
            let signal = match options.get("signal") {
                Some(Value::Object(signal)) => Some(signal),
                _ => None,
            };
            (capture, passive, once, signal)
        }
        _ => (false, None, false, None),
    }
}

pub(crate) fn event_object(event_type: String, bubbles: bool, cancelable: bool) -> Object {
    let event = Object::with_prototype(crate::event_interfaces::prototype("Event"));
    event.set("type", Value::String(event_type));
    event.set("bubbles", Value::Boolean(bubbles));
    event.set("cancelable", Value::Boolean(cancelable));
    event.set("composed", Value::Boolean(false));
    event.set("isTrusted", Value::Boolean(false));
    event.set("timeStamp", Value::Number(0.0));
    event.set("defaultPrevented", Value::Boolean(false));
    event.set("target", Value::Null);
    event.set("currentTarget", Value::Null);
    event.set("eventPhase", Value::Number(0.0));
    event.set("__dispatchFlag", Value::Boolean(false));
    event.set("__stopPropagation", Value::Boolean(false));
    event.set("__stopImmediatePropagation", Value::Boolean(false));
    event.set("__passiveListener", Value::Boolean(false));

    event
}

pub(crate) fn error_event(
    message: impl Into<String>,
    filename: impl Into<String>,
    lineno: usize,
    colno: usize,
    error: Value,
) -> Object {
    let event = event_object("error".into(), false, false);
    event.set("message", Value::String(message.into()));
    event.set("filename", Value::String(filename.into()));
    event.set("lineno", Value::Number(lineno as f64));
    event.set("colno", Value::Number(colno as f64));
    event.set("error", error);
    event
}

/// Implements the JavaScript `AbortController()` constructor used to cancel
/// event listeners registered with its signal.
pub fn abort_controller_constructor(_arguments: &[Value]) -> JsResult<Value> {
    let controller = Object::new();
    let signal = Object::new();
    signal.set("aborted", Value::Boolean(false));
    let abort_signal = signal.clone();
    controller.set("signal", Value::Object(signal));
    controller.set_method(
        "abort",
        Arc::new(move |_| {
            abort_signal.set("aborted", Value::Boolean(true));
            Ok(Value::Undefined)
        }),
    );
    Ok(Value::Object(controller))
}

/// Implements the JavaScript `Event(type, options)` constructor supported by
/// this runtime. The JavaScript parser does not currently support `new`, so
/// the constructor is callable directly.
pub fn event_constructor(arguments: &[Value]) -> JsResult<Value> {
    let Some(event_type) = arguments.first() else {
        log::debug!("Event() called without an event type");
        return Err(JsError::new("Event() expects an event type"));
    };
    let (bubbles, cancelable) = match arguments.get(1) {
        Some(Value::Object(options)) => (
            options
                .get("bubbles")
                .is_some_and(|value| javascript_truthy(&value)),
            options
                .get("cancelable")
                .is_some_and(|value| javascript_truthy(&value)),
        ),
        _ => (false, false),
    };
    log::trace!("constructing Event {event_type}");
    Ok(Value::Object(event_object(
        event_type.to_string(),
        bubbles,
        cancelable,
    )))
}

/// Implements the DOM Standard's `CustomEvent(type, eventInitDict)` constructor.
///
/// The `detail` member preserves its original JavaScript value and defaults to
/// `null`, while `bubbles` and `cancelable` use the same defaults as `Event`.
/// The legacy `initCustomEvent()` method is also provided for compatibility.
pub fn custom_event_constructor(arguments: &[Value]) -> JsResult<Value> {
    let Some(event_type) = arguments.first() else {
        return Err(JsError::new("CustomEvent() expects an event type"));
    };
    let (bubbles, cancelable, detail) = match arguments.get(1) {
        Some(Value::Object(options) | Value::Array(options)) => (
            options
                .get("bubbles")
                .is_some_and(|value| javascript_truthy(&value)),
            options
                .get("cancelable")
                .is_some_and(|value| javascript_truthy(&value)),
            options.get("detail").unwrap_or(Value::Null),
        ),
        _ => (false, false, Value::Null),
    };
    let event = event_object(event_type.to_string(), bubbles, cancelable);
    event.set("detail", detail);

    let init_event = event.clone();
    event.set_method(
        "initCustomEvent",
        Arc::new(move |arguments| {
            if matches!(init_event.get("__dispatchFlag"), Some(Value::Boolean(true))) {
                return Ok(Value::Undefined);
            }
            let Some(event_type) = arguments.first() else {
                return Err(JsError::new("initCustomEvent() expects an event type"));
            };
            let bubbles = arguments.get(1).is_some_and(javascript_truthy);
            let cancelable = arguments.get(2).is_some_and(javascript_truthy);
            let detail = arguments.get(3).cloned().unwrap_or(Value::Null);
            init_event.set("type", Value::String(event_type.to_string()));
            init_event.set("bubbles", Value::Boolean(bubbles));
            init_event.set("cancelable", Value::Boolean(cancelable));
            init_event.set("detail", detail);
            Ok(Value::Undefined)
        }),
    );
    Ok(Value::Object(event))
}

/// Implements the UI Events/Input Events `InputEvent(type, eventInitDict)`
/// constructor supported by this runtime.
///
/// `bubbles` and `cancelable` default to `false`; `data` and `dataTransfer`
/// default to `null`; `inputType` defaults to the empty string; and
/// `isComposing` defaults to `false`. The returned object can be dispatched
/// through the shared `Node`/`EventTarget` path.
pub fn input_event_constructor(arguments: &[Value]) -> JsResult<Value> {
    let Some(event_type) = arguments.first() else {
        return Err(JsError::new("InputEvent() expects an event type"));
    };
    let options = match arguments.get(1) {
        Some(Value::Object(options) | Value::Array(options)) => Some(options),
        _ => None,
    };
    let boolean = |name: &str| {
        options
            .and_then(|options| options.get(name))
            .is_some_and(|value| javascript_truthy(&value))
    };
    let number = |name: &str| {
        options
            .and_then(|options| options.get(name))
            .and_then(|value| match value {
                Value::Number(value) => Some(value),
                _ => None,
            })
            .unwrap_or(0.0)
    };
    let property = |name: &str, default: Value| {
        options
            .and_then(|options| options.get(name))
            .filter(|value| !matches!(value, Value::Undefined))
            .unwrap_or(default)
    };
    let event = event_object(
        event_type.to_string(),
        boolean("bubbles"),
        boolean("cancelable"),
    );
    event.set("composed", Value::Boolean(boolean("composed")));
    event.set("view", property("view", Value::Null));
    event.set("detail", Value::Number(number("detail")));
    event.set("data", property("data", Value::Null));
    event.set(
        "inputType",
        Value::String(
            options
                .and_then(|options| options.get("inputType"))
                .filter(|value| !matches!(value, Value::Undefined))
                .map_or_else(String::new, |value| value.to_string()),
        ),
    );
    event.set("isComposing", Value::Boolean(boolean("isComposing")));
    event.set("dataTransfer", property("dataTransfer", Value::Null));
    Ok(Value::Object(event))
}

/// Implements the HTML Standard's `HashChangeEvent` constructor.
pub fn hashchange_event_constructor(arguments: &[Value]) -> JsResult<Value> {
    let Some(event_type) = arguments.first() else {
        return Err(JsError::new("HashChangeEvent() expects an event type"));
    };
    let event = event_object(event_type.to_string(), false, false);
    if let Some(Value::Object(init) | Value::Array(init)) = arguments.get(1) {
        if let Some(value) = init.get_property("oldURL")? {
            event.set("oldURL", Value::String(value.to_string()));
        }
        if let Some(value) = init.get_property("newURL")? {
            event.set("newURL", Value::String(value.to_string()));
        }
    }
    event.set(
        "oldURL",
        event.get("oldURL").unwrap_or(Value::String(String::new())),
    );
    event.set(
        "newURL",
        event.get("newURL").unwrap_or(Value::String(String::new())),
    );
    Ok(Value::Object(event))
}

/// Implements the DOM Standard's `EventTarget.addEventListener()` listener
/// registration algorithm for a document or exposed element target.
///
/// Listener records are retained with their `capture`, `passive`, `once`, and
/// `signal` options, and duplicate `(type, callback, capture)` registrations
/// are ignored. Registered callbacks are invoked by `dispatchEvent`, and
/// listeners associated with an aborted signal are removed before dispatch.
pub fn add_event_listener(document: &Document, arguments: &[Value]) -> JsResult<Value> {
    add_event_listener_at(document, None, arguments)
}

pub(crate) fn event_target_for(document: &Document, node: Option<NodeID>) -> EventTargetRef {
    let target = match node {
        None => document.event_target.clone(),
        Some(node) => {
            let mut targets = document
                .event_targets
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            targets
                .entry(node.get())
                .or_insert_with(|| Arc::new(Mutex::new(EventTarget::default())))
                .clone()
        }
    };
    // Listeners must run with the realm's globals visible, whichever path
    // created the target.
    if let Some(evaluator) = &document.event_evaluator {
        let mut locked = lock_event_target(&target);
        if locked.evaluator.is_none() {
            locked.evaluator = Some(evaluator.clone());
        }
    }
    target
}

/// Registers a listener on an arbitrary EventTarget.
pub(crate) fn add_event_listener_to_target(
    target_ref: &EventTargetRef,
    arguments: &[Value],
    target_name: &str,
) -> JsResult<Value> {
    let [event_type, callback, options @ ..] = arguments else {
        return Err(JsError::new(format!(
            "{target_name}.addEventListener() expects a type and callback"
        )));
    };

    let event_type = event_type.to_string();
    let is_null_callback = matches!(callback, Value::Null | Value::Undefined);
    if !is_null_callback {
        match callback {
            Value::Function(_) => {}
            Value::Object(callback)
                if matches!(callback.get("handleEvent"), Some(Value::Function(_))) => {}
            Value::Object(_) => {
                return Err(JsError::new(
                    "event listener object must define handleEvent",
                ));
            }
            _ => {
                return Err(JsError::new(
                    "event listener callback must be a function, object, or null",
                ));
            }
        }
    }

    let (capture, passive, once, signal) = event_listener_options(options.first());
    let passive = passive.or_else(|| {
        matches!(
            event_type.as_str(),
            "touchstart" | "touchmove" | "wheel" | "mousewheel"
        )
        .then_some(true)
    });
    if signal
        .as_ref()
        .and_then(|signal| signal.get("aborted"))
        .is_some_and(|aborted| javascript_truthy(&aborted))
        || is_null_callback
    {
        return Ok(Value::Undefined);
    }

    let mut target = lock_event_target(target_ref);
    if target.listeners().iter().any(|listener| {
        listener.event_type == event_type
            && listener.capture == capture
            && listener.callback == *callback
    }) {
        return Ok(Value::Undefined);
    }
    target.listeners_mut().push(EventListener {
        event_type,
        callback: callback.clone(),
        capture,
        passive,
        once,
        signal,
    });
    Ok(Value::Undefined)
}

pub(crate) fn add_event_listener_at(
    document: &Document,
    node: Option<NodeID>,
    arguments: &[Value],
) -> JsResult<Value> {
    add_event_listener_to_target(
        &event_target_for(document, node),
        arguments,
        if node.is_some() {
            "element"
        } else {
            "document"
        },
    )
}

/// Implements `EventTarget.removeEventListener()` for the document target.
///
/// Removal matches the DOM listener key of `(type, callback, capture)`;
/// `passive`, `once`, and `signal` do not participate in the match.
pub fn remove_event_listener(document: &Document, arguments: &[Value]) -> JsResult<Value> {
    remove_event_listener_at(document, None, arguments)
}

pub(crate) fn remove_event_listener_at(
    document: &Document,
    node: Option<NodeID>,
    arguments: &[Value],
) -> JsResult<Value> {
    let [event_type, callback, _options @ ..] = arguments else {
        log::debug!("removeEventListener() called with too few arguments");
        return Err(JsError::new(
            "document.removeEventListener() expects a type and callback",
        ));
    };
    let event_type = event_type.to_string();
    if matches!(callback, Value::Null | Value::Undefined) {
        return Ok(Value::Undefined);
    }
    if !matches!(callback, Value::Function(_) | Value::Object(_)) {
        log::debug!("removeEventListener({event_type}) callback has an unsupported type");
        return Err(JsError::new(
            "document.removeEventListener() callback must be a function, object, or null",
        ));
    }
    remove_event_listener_from_target(&event_target_for(document, node), arguments)
}

pub(crate) fn remove_event_listener_from_target(
    target_ref: &EventTargetRef,
    arguments: &[Value],
) -> JsResult<Value> {
    let [event_type, callback, options @ ..] = arguments else {
        return Err(JsError::new(
            "removeEventListener() expects a type and callback",
        ));
    };
    let event_type = event_type.to_string();
    if matches!(callback, Value::Null | Value::Undefined) {
        return Ok(Value::Undefined);
    }
    if !matches!(callback, Value::Function(_) | Value::Object(_)) {
        return Err(JsError::new(
            "event listener callback must be a function, object, or null",
        ));
    }
    let (capture, _, _, _) = event_listener_options(options.first());
    let mut target = lock_event_target(target_ref);
    target.listeners_mut().retain(|listener| {
        !(listener.event_type == event_type
            && listener.capture == capture
            && listener.callback == *callback)
    });
    Ok(Value::Undefined)
}

/// Calls one listener. Function listeners run with `this` bound to the
/// event's current target; `handleEvent` runs with `this` bound to its object.
fn invoke_event_listener(
    evaluator: Option<&ScriptEvaluator>,
    callback: &Value,
    event: &Object,
) -> JsResult<Value> {
    let current_target = event.get("currentTarget").unwrap_or(Value::Undefined);
    match callback {
        Value::Function(callback) => evaluator.map_or_else(
            || callback.call_with_this(current_target.clone(), &[Value::Object(event.clone())]),
            |evaluator| {
                evaluator.call_with_this_reentrant(
                    callback,
                    current_target.clone(),
                    &[Value::Object(event.clone())],
                )
            },
        ),
        Value::Object(callback) => match callback.get("handleEvent") {
            Some(Value::Function(handle_event)) => evaluator.map_or_else(
                || {
                    handle_event.call_with_this(
                        Value::Object(callback.clone()),
                        &[Value::Object(event.clone())],
                    )
                },
                |evaluator| {
                    evaluator.call_with_this_reentrant(
                        &handle_event,
                        Value::Object(callback.clone()),
                        &[Value::Object(event.clone())],
                    )
                },
            ),
            _ => Err(JsError::new(
                "event listener object has no handleEvent method",
            )),
        },
        _ => Err(JsError::new("invalid event listener callback")),
    }
}

pub(crate) fn dispatch_event_with_target(
    document: &Document,
    target_object: &Object,
    arguments: &[Value],
) -> JsResult<Value> {
    dispatch_event_at(document, None, target_object, arguments)
}

/// Validates script redispatch and clears the trust of a browser-created event.
pub(crate) fn prepare_script_dispatch(arguments: &[Value]) -> JsResult<()> {
    if let [Value::Object(event)] = arguments {
        if matches!(event.get("__dispatchFlag"), Some(Value::Boolean(true))) {
            let error = Object::new();
            error.set("name", Value::String("InvalidStateError".into()));
            error.set(
                "message",
                Value::String("The event is already being dispatched".into()),
            );
            return Err(JsError::thrown(Value::Object(error)));
        }
        event.update_read_only("isTrusted", Value::Boolean(false));
    }
    Ok(())
}

fn invoke_listeners(
    evaluator: Option<&ScriptEvaluator>,
    target: &EventTargetRef,
    event: &Object,
    event_type: &str,
    current_target: &Object,
    capture: bool,
    phase: f64,
) {
    lock_event_target(target)
        .listeners_mut()
        .retain(|listener| {
            !listener
                .signal
                .as_ref()
                .and_then(|signal| signal.get("aborted"))
                .is_some_and(|aborted| javascript_truthy(&aborted))
        });
    event.set("currentTarget", Value::Object(current_target.clone()));
    event.set("eventPhase", Value::Number(phase));
    let listeners = lock_event_target(target)
        .listeners()
        .iter()
        .filter(|listener| listener.event_type == event_type && listener.capture == capture)
        .cloned()
        .collect::<Vec<_>>();
    log::trace!(
        "invoking {} {event_type} listeners (capture: {capture}, phase: {phase})",
        listeners.len()
    );
    for listener in listeners {
        if matches!(
            event.get("__stopImmediatePropagation"),
            Some(Value::Boolean(true))
        ) {
            break;
        }
        if listener.once {
            lock_event_target(target).listeners_mut().retain(|current| {
                !(current.event_type == listener.event_type
                    && current.capture == listener.capture
                    && current.callback == listener.callback)
            });
        }
        event.set(
            "__passiveListener",
            Value::Boolean(listener.passive.unwrap_or(false)),
        );
        if let Err(error) = invoke_event_listener(evaluator, &listener.callback, event) {
            log::warn!("{event_type} listener threw: {}", error.describe());
        }
        event.set("__passiveListener", Value::Boolean(false));
    }
}

/// Dispatches an event on a standalone EventTarget, such as Window.
pub(crate) fn dispatch_event_target(
    target: &EventTargetRef,
    target_object: &Object,
    arguments: &[Value],
) -> JsResult<Value> {
    dispatch_event_target_with_target(
        target,
        target_object,
        Value::Object(target_object.clone()),
        arguments,
    )
}

/// Dispatches an event on a standalone EventTarget while reporting a
/// different `event.target`, such as the Window `load` event whose target is
/// the Document.
pub(crate) fn dispatch_event_target_with_target(
    target: &EventTargetRef,
    target_object: &Object,
    event_target_value: Value,
    arguments: &[Value],
) -> JsResult<Value> {
    let [Value::Object(event)] = arguments else {
        return Err(JsError::new("dispatchEvent() expects one Event object"));
    };
    let Some(Value::String(event_type)) = event.get("type") else {
        return Err(JsError::new("dispatchEvent() expects an Event object"));
    };

    event.set("target", event_target_value);
    event.set("currentTarget", Value::Object(target_object.clone()));
    event.set("eventPhase", Value::Number(2.0));
    event.set("__dispatchFlag", Value::Boolean(true));
    event.set("__stopPropagation", Value::Boolean(false));
    event.set("__stopImmediatePropagation", Value::Boolean(false));
    let evaluator = event_evaluator(target);
    invoke_listeners(
        evaluator.as_ref(),
        target,
        event,
        &event_type,
        target_object,
        true,
        2.0,
    );
    let handler_cancelled = if event_type == "error" {
        invoke_window_error_handler(evaluator.as_ref(), target_object, event)
    } else {
        false
    };
    if !matches!(
        event.get("__stopImmediatePropagation"),
        Some(Value::Boolean(true))
    ) {
        invoke_listeners(
            evaluator.as_ref(),
            target,
            event,
            &event_type,
            target_object,
            false,
            2.0,
        );
    }
    event.set("eventPhase", Value::Number(0.0));
    event.set("currentTarget", Value::Null);
    event.set("__dispatchFlag", Value::Boolean(false));
    Ok(Value::Boolean(
        !handler_cancelled && !matches!(event.get("defaultPrevented"), Some(Value::Boolean(true))),
    ))
}

/// Dispatches an event on a standalone target while retaining the event's
/// existing target, for the final Window phase of a bubbling event.
pub(crate) fn dispatch_event_target_preserving_target(
    target: &EventTargetRef,
    target_object: &Object,
    arguments: &[Value],
) -> JsResult<Value> {
    let [Value::Object(event)] = arguments else {
        return Err(JsError::new("dispatchEvent() expects one Event object"));
    };
    let event_target = event.get("target").unwrap_or(Value::Null);
    dispatch_event_target_with_target(target, target_object, event_target, arguments)
}

fn invoke_window_error_handler(
    evaluator: Option<&ScriptEvaluator>,
    target: &Object,
    event: &Object,
) -> bool {
    let Some(Value::Function(handler)) = target.get("onerror") else {
        return false;
    };
    let arguments = [
        event.get("message").unwrap_or(Value::Undefined),
        event.get("filename").unwrap_or(Value::Undefined),
        event.get("lineno").unwrap_or(Value::Undefined),
        event.get("colno").unwrap_or(Value::Undefined),
        event.get("error").unwrap_or(Value::Undefined),
    ];
    match evaluator.map_or_else(
        || handler.call_with_this(Value::Object(target.clone()), &arguments),
        |evaluator| {
            evaluator.call_with_this_reentrant(&handler, Value::Object(target.clone()), &arguments)
        },
    ) {
        Ok(Value::Boolean(true)) => true,
        Ok(_) => false,
        Err(error) => {
            log::warn!("window.onerror handler threw: {error}");
            false
        }
    }
}

/// Reports an uncaught script error to a Window's `onerror` handler.
///
/// The handler receives the HTML Standard's legacy `(message, source, line,
/// column, error)` arguments. The original script error remains the returned
/// host error; returning `true` only suppresses the event's default action.
///
/// When the error names its script ([`js::JsError::script`]) that name is
/// the event's `filename`; otherwise `source` is. Unless a handler cancels
/// the event, the error is also written to the Window's `console.error` as
/// `Uncaught <message>` followed by `    at <script>:<line>:<column>` when
/// the location is known, so it reaches the DevTools console.
pub fn report_window_error(window: &Object, error: &js::JsError, source: &str) -> JsResult<Value> {
    let value = error.clone().into_caught_value();
    let (line, column) = error.location.map_or((0, 0), |location| {
        (location.line as usize, location.column as usize)
    });
    let filename = error.script.as_deref().unwrap_or(source);
    let event = error_event(&error.message, filename, line, column, value);
    let Some(Value::Function(report)) = window.get("__reportError") else {
        return Err(JsError::new("window error reporter is not installed"));
    };
    let result = report.call(&[Value::Object(event)]);
    if matches!(result, Ok(Value::Boolean(true)))
        && let Some(Value::Object(console)) = window.get("console")
        && let Some(Value::Function(log_error)) = console.get("error")
    {
        let mut text = if error.message.starts_with("Uncaught") {
            error.message.clone()
        } else {
            format!("Uncaught {}", error.message)
        };
        if let Some(location) = error.location {
            text.push_str(&format!(
                "\n    at {filename}:{}:{}",
                location.line, location.column
            ));
        }
        let _ = log_error.call_with_this(Value::Object(console), &[Value::String(text)]);
    }
    result
}

fn element_for_node(document: &Document, node: NodeID) -> Option<Element> {
    document
        .elements
        .iter()
        .find(|element| element.node == node)
        .cloned()
}

pub(crate) fn dispatch_event_at(
    document: &Document,
    node: Option<NodeID>,
    target_object: &Object,
    arguments: &[Value],
) -> JsResult<Value> {
    let [Value::Object(event)] = arguments else {
        log::debug!("dispatchEvent() called without an Event object");
        return Err(JsError::new(
            "document.dispatchEvent() expects one Event object",
        ));
    };
    let Some(Value::String(event_type)) = event.get("type") else {
        log::debug!("dispatchEvent() called with an object that has no event type");
        return Err(JsError::new(
            "document.dispatchEvent() expects an Event object",
        ));
    };

    if log::log_enabled!(log::Level::Debug) {
        let listener_count = lock_event_target(&event_target_for(document, node))
            .listeners()
            .iter()
            .filter(|listener| listener.event_type == event_type)
            .count();
        log::debug!(
            "dispatching {event_type} at {} ({listener_count} listeners)",
            if node.is_some() {
                "element"
            } else {
                "document"
            }
        );
    }
    event.set("target", Value::Object(target_object.clone()));
    event.set("currentTarget", Value::Object(target_object.clone()));
    event.set("eventPhase", Value::Number(2.0));
    event.set("__dispatchFlag", Value::Boolean(true));
    event.set("__stopPropagation", Value::Boolean(false));
    event.set("__stopImmediatePropagation", Value::Boolean(false));

    let mut path = Vec::new();
    let mut current = node;
    while let Some(current_node) = current {
        path.push(current_node);
        current = document
            .source_document
            .as_ref()
            .and_then(|source| source.get_node(current_node).and_then(|n| n.get_parent()));
    }
    let document_target = document.event_target.clone();
    // Clones share the event target, so this is the evaluator installed at
    // registration even when `document` itself was copied before that.
    let evaluator = event_evaluator(&document_target);
    if node.is_none() {
        return dispatch_event_target(&document_target, target_object, arguments);
    }
    // Build the dispatch path once. Detached trees have no document ancestor.
    // Reuse registered wrappers so event.currentTarget has normal DOM identity.
    let ancestors: Vec<_> = path
        .iter()
        .skip(1)
        .filter_map(|id| {
            let is_document = document
                .html_document()?
                .get_node(*id)
                .is_some_and(|data| matches!(data.get_kind(), html::NodeKind::Document));
            if is_document {
                let object = document
                    .script_bindings()
                    .map(|bindings| bindings.document)
                    .unwrap_or_default();
                Some((document_target.clone(), object))
            } else {
                let object = document.cached_script_element(*id).or_else(|| {
                    element_for_node(document, *id).map(|element| {
                        element_object(element, Arc::new(Mutex::new(document.clone())))
                    })
                })?;
                Some((event_target_for(document, Some(*id)), object))
            }
        })
        .collect();
    // The propagation path for `Event.composedPath()`: the target, then its
    // ancestors up to the document.
    let mut composed = vec![Value::Object(target_object.clone())];
    composed.extend(
        ancestors
            .iter()
            .map(|(_, object)| Value::Object(object.clone())),
    );
    event.set("__composedPath", crate::interfaces::array(composed));
    event.set_enumerable("__composedPath", false);
    for (target, object) in ancestors.iter().rev() {
        if matches!(event.get("__stopPropagation"), Some(Value::Boolean(true))) {
            break;
        }
        invoke_listeners(
            evaluator.as_ref(),
            target,
            event,
            &event_type,
            object,
            true,
            1.0,
        );
    }
    if !matches!(event.get("__stopPropagation"), Some(Value::Boolean(true))) {
        let target = event_target_for(document, node);
        invoke_listeners(
            evaluator.as_ref(),
            &target,
            event,
            &event_type,
            target_object,
            true,
            2.0,
        );
        if !matches!(
            event.get("__stopImmediatePropagation"),
            Some(Value::Boolean(true))
        ) {
            invoke_listeners(
                evaluator.as_ref(),
                &target,
                event,
                &event_type,
                target_object,
                false,
                2.0,
            );
        }
    }
    if matches!(event.get("bubbles"), Some(Value::Boolean(true))) {
        for (target, object) in &ancestors {
            if matches!(event.get("__stopPropagation"), Some(Value::Boolean(true))) {
                break;
            }
            invoke_listeners(
                evaluator.as_ref(),
                target,
                event,
                &event_type,
                object,
                false,
                3.0,
            );
        }
    }

    event.set("eventPhase", Value::Number(0.0));
    event.set("currentTarget", Value::Null);
    event.set("__dispatchFlag", Value::Boolean(false));
    Ok(Value::Boolean(!matches!(
        event.get("defaultPrevented"),
        Some(Value::Boolean(true))
    )))
}

/// Implements `EventTarget.dispatchEvent()` for the document target.
pub fn dispatch_event(document: &Document, arguments: &[Value]) -> JsResult<Value> {
    dispatch_event_with_target(document, &Object::new(), arguments)
}

/// Dispatches a `click` event whose target is the document.
///
/// The event bubbles and is cancelable, as a user `click` does. Listeners
/// registered with `document.addEventListener('click', ...)` run, in both the
/// capture and bubble phases at the document. This does not hit-test an
/// element, so listeners registered on an element do not run.
///
/// `document` must be the document registered in the realm, or a clone of it.
/// Clones share the listener list.
pub fn dispatch_click(document: &Document) -> JsResult<Value> {
    let options = Object::new();
    options.set("bubbles", Value::Boolean(true));
    options.set("cancelable", Value::Boolean(true));
    let event = event_constructor(&[Value::String("click".into()), Value::Object(options)])?;
    dispatch_event(document, &[event])
}

/// Dispatches a user `click` event at the element containing `node`.
///
/// `node` is usually the result of a layout hit test. A non-element node,
/// such as text, targets its nearest element ancestor, matching how pointer
/// events are retargeted in the DOM. The event bubbles and is cancelable, so
/// listeners on the target, its ancestors, and the document run in capture,
/// target, and bubble order. When no element contains `node`, the click
/// targets the document as [`dispatch_click`] does.
///
/// `document` must be the document registered in the realm, or a clone of it.
/// Clones share listener lists. Returns `false` when a listener called
/// `preventDefault()`.
pub fn dispatch_click_at(document: &Document, node: NodeID) -> JsResult<Value> {
    dispatch_click_at_in(
        document,
        node,
        Arc::new(Mutex::new(document.clone())),
        ClickModifiers::default(),
    )
}

/// Keyboard modifiers held during a user click.
///
/// They are exposed on the `click` event as `ctrlKey`, `shiftKey`,
/// `altKey`, and `metaKey`, and choose where a followed hyperlink opens:
/// Ctrl or Meta (Cmd on macOS) opens a background tab and Shift a
/// foreground tab, through
/// [`Document::set_new_context_navigation`](crate::Document::set_new_context_navigation).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClickModifiers {
    /// Whether Control was held.
    pub ctrl_key: bool,
    /// Whether Shift was held.
    pub shift_key: bool,
    /// Whether Alt (Option on macOS) was held.
    pub alt_key: bool,
    /// Whether Meta (Command on macOS, Windows key elsewhere) was held.
    pub meta_key: bool,
}

/// Dispatches a user `click` like [`dispatch_click_at`] in the live document
/// registered with
/// [`register_shared_document_with_location`](crate::register_shared_document_with_location).
///
/// The event target's element object mutates `document` itself, so a
/// listener's `event.target.setAttribute(...)` changes the live tree. The
/// lock is released while listeners run, because they lock it themselves.
pub fn dispatch_click_at_live(document: &Arc<Mutex<Document>>, node: NodeID) -> JsResult<Value> {
    dispatch_click_at_live_with_modifiers(document, node, ClickModifiers::default())
}

/// Dispatches a user `click` at the element containing `node` with the
/// keyboard `modifiers` held, then runs the activation behavior of the
/// nearest activatable element unless a listener canceled the click.
///
/// Activation follows hyperlinks (see [`ClickModifiers`] for new tabs),
/// submits forms from submit buttons, resets forms from reset buttons, and
/// toggles checkboxes and radio buttons. Disabled form controls have no
/// activation behavior. Returns `false` when a listener called
/// `preventDefault()`.
pub fn dispatch_click_at_live_with_modifiers(
    document: &Arc<Mutex<Document>>,
    node: NodeID,
    modifiers: ClickModifiers,
) -> JsResult<Value> {
    let snapshot = document.lock().unwrap().clone();
    dispatch_click_at_in(&snapshot, node, Arc::clone(document), modifiers)
}

/// Dispatches a CSS `AnimationEvent` at the element containing `node` in the
/// live document, as the browser's frame loop does for CSS animations.
///
/// `event_type` is `animationstart`, `animationiteration`, `animationend`, or
/// `animationcancel`. The event bubbles, is not cancelable, and carries
/// `animationName`, `elapsedTime` (seconds), and `pseudoElement` (an empty
/// string for the element itself). A non-element `node` targets its nearest
/// element ancestor; when none exists nothing is dispatched and `false` is
/// returned. Otherwise the result is the `dispatchEvent` return value.
///
/// Limitation: the event is a plain `Event` with the `AnimationEvent`
/// fields set on it; `event instanceof AnimationEvent` is not guaranteed.
pub fn dispatch_animation_event_live(
    document: &Arc<Mutex<Document>>,
    node: NodeID,
    event_type: &str,
    animation_name: &str,
    elapsed_time: f64,
    pseudo_element: &str,
) -> JsResult<Value> {
    let snapshot = document.lock().unwrap().clone();
    let Some(element) = nearest_element(&snapshot, node) else {
        log::debug!("animation event target {node:?} has no element");
        return Ok(Value::Boolean(false));
    };
    let options = Object::new();
    options.set("bubbles", Value::Boolean(true));
    options.set("cancelable", Value::Boolean(false));
    let event = event_constructor(&[Value::String(event_type.into()), Value::Object(options)])?;
    if let Value::Object(event) = &event {
        event.set("animationName", Value::String(animation_name.into()));
        event.set("elapsedTime", Value::Number(elapsed_time));
        event.set("pseudoElement", Value::String(pseudo_element.into()));
    }
    let target_node = element.node;
    let target = element_object(element, Arc::clone(document));
    dispatch_event_at(&snapshot, Some(target_node), &target, &[event])
}

fn dispatch_click_at_in(
    document: &Document,
    node: NodeID,
    target_document: Arc<Mutex<Document>>,
    modifiers: ClickModifiers,
) -> JsResult<Value> {
    let Some(element) = nearest_element(document, node) else {
        log::debug!("click target has no element; dispatching at the document");
        return dispatch_click(document);
    };
    let options = Object::new();
    options.set("bubbles", Value::Boolean(true));
    options.set("cancelable", Value::Boolean(true));
    let event = event_constructor(&[Value::String("click".into()), Value::Object(options)])?;
    if let Value::Object(event) = &event {
        event.set("ctrlKey", Value::Boolean(modifiers.ctrl_key));
        event.set("shiftKey", Value::Boolean(modifiers.shift_key));
        event.set("altKey", Value::Boolean(modifiers.alt_key));
        event.set("metaKey", Value::Boolean(modifiers.meta_key));
        event.set("button", Value::Number(0.0));
        event.set("detail", Value::Number(1.0));
    }
    let target_node = element.node;
    let target = element_object(element.clone(), Arc::clone(&target_document));
    let activation = {
        let live = target_document.lock().unwrap();
        crate::element::activation_target(&live, target_node)
    };
    let pre_activation = activation
        .map(|node| crate::element::pre_activate(&target_document, node))
        .unwrap_or(crate::element::PreActivation::None);
    // Listeners observe the checkedness pre-activation set.
    let document = target_document.lock().unwrap().clone();
    let result = dispatch_event_at(&document, Some(target_node), &target, &[event])?;
    if let Some(activation) = activation {
        if matches!(result, Value::Boolean(true)) {
            crate::element::activate(&target_document, activation, pre_activation, modifiers)?;
        } else {
            crate::element::cancel_activation(&target_document, activation, pre_activation);
        }
    }
    Ok(result)
}

/// Runs the HTML activation default action for a hyperlink.
///
/// Navigation is sent through the document's registered `Location` object so
/// the browser-owned `LocationNavigate` callback remains the single command
/// path for both script and user navigation. `_top` and `_parent` resolve to
/// this crate's only browsing context. `_blank` and other names, or a
/// `new_tab` request (`Some(background)`), open a new tab through
/// [`Document::set_new_context_navigation`](crate::Document::set_new_context_navigation);
/// without that hook they are ignored.
pub(crate) fn follow_link(
    target_document: &Arc<Mutex<Document>>,
    element: &Element,
    target: &Object,
    new_tab: Option<bool>,
) -> JsResult<()> {
    let document = target_document.lock().unwrap().clone();
    if element.namespace != html::Namespace::Html
        || !matches!(element.local_name.as_str(), "a" | "area")
    {
        return Ok(());
    }
    // Activation behavior observes the hyperlink after click listeners have
    // run. The original element is only used for its stable node identity.
    let element = document
        .element_snapshot(element.node)
        .unwrap_or_else(|| element.clone());
    let Some(raw_href) = element.get_attribute("href") else {
        return Ok(());
    };
    let target_name = element
        .get_attribute("target")
        .unwrap_or("_self")
        .trim()
        .to_ascii_lowercase();
    let new_tab = new_tab.or_else(|| {
        (!matches!(target_name.as_str(), "" | "_self" | "_top" | "_parent")).then_some(false)
    });
    let Some(Value::String(href)) = target.get("href") else {
        return Ok(());
    };
    if href.is_empty() {
        return Ok(());
    }
    if raw_href
        .get(..11)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("javascript:"))
    {
        if new_tab.is_some() {
            return Ok(());
        }
        // The runtime can execute javascript URLs in the page realm. A
        // string completion would replace the document in a full browser;
        // document replacement is intentionally unsupported here.
        let source = &raw_href[11..];
        if let Some(evaluator) = document.event_evaluator.as_ref()
            && let Err(error) = evaluator.evaluate_script(source)
        {
            log::warn!("javascript URL execution failed: {error}");
        }
        return Ok(());
    }
    if let Some(background) = new_tab {
        match (document.new_context_navigation(), net::Url::parse(&href)) {
            (Some(navigate), Ok(url)) => {
                navigate(url, crate::NavigationBehavior::NewTab { background });
            }
            (None, _) => log::debug!("link needs a new browsing context; none is available"),
            (_, Err(error)) => log::debug!("link URL {href:?} is invalid: {error}"),
        }
        return Ok(());
    }
    let Some(bindings) = document.script_bindings() else {
        return Ok(());
    };
    let Some(Value::Object(location)) = bindings.document.get("location") else {
        return Ok(());
    };
    location.set_property("href", Value::String(href))
}

fn nearest_element(document: &Document, node: NodeID) -> Option<Element> {
    let mut current = Some(node);
    while let Some(node) = current {
        if let Some(element) = element_for_node(document, node) {
            return Some(element);
        }
        current = document
            .source_document
            .as_ref()
            .and_then(|source| source.get_node(node))
            .and_then(|node| node.get_parent());
    }
    None
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use html::parse_raw_html;
    use js::{JsError, Realm, Value};

    use super::*;
    use crate::alert::{AlertSink, register_alert};
    use crate::document::{Document, register_document};

    #[derive(Default)]
    struct TestAlert {
        messages: Mutex<Vec<String>>,
    }

    impl AlertSink for TestAlert {
        fn alert(&self, message: &str) {
            self.messages.lock().unwrap().push(message.to_owned());
        }
    }

    #[test]
    fn registration_exposes_document_add_event_listener_to_javascript() {
        let html_document = parse_raw_html("<main></main>");
        let document = Document::from_html_document(&html_document);
        let target = document.event_target.clone();
        let mut realm = Realm::new();
        register_document(&mut realm, document).unwrap();

        assert_eq!(
            realm.evaluate_script(
                "function callback(event) {} document.addEventListener('ready', callback)",
            ),
            Ok(Value::Undefined)
        );
        assert_eq!(lock_event_target(&target).listeners().len(), 1);
    }

    #[test]
    fn dispatch_click_invokes_a_document_listener() {
        let sink = Arc::new(TestAlert::default());
        let html_document = parse_raw_html("<main></main>");
        let document = Document::from_html_document(&html_document);
        let retained = document.clone();
        let mut realm = Realm::new();
        register_alert(&mut realm, sink.clone()).unwrap();
        register_document(&mut realm, document).unwrap();

        assert_eq!(
            realm.evaluate_script(
                "function callback() { alert('Clicked') }\n\
                 document.addEventListener('click', callback)",
            ),
            Ok(Value::Undefined)
        );
        assert_eq!(dispatch_click(&retained), Ok(Value::Boolean(true)));
        assert_eq!(sink.messages.lock().unwrap().as_slice(), ["Clicked"]);
    }

    #[test]
    fn javascript_event_dispatch_invokes_callbacks_and_remove_works() {
        let html_document = parse_raw_html("<main></main>");
        let mut realm = Realm::new();
        register_document(&mut realm, Document::from_html_document(&html_document)).unwrap();

        assert_eq!(
            realm.evaluate_script(
                "var count = 0\n\
                 function callback(event) { count = count + 1 }\n\
                 document.addEventListener('ready', callback)\n\
                 document.dispatchEvent(Event('ready'))\n\
                 document.dispatchEvent(Event('ready'))\n\
                 count",
            ),
            Ok(Value::Number(2.0))
        );
    }

    #[test]
    fn element_events_capture_target_and_bubble_to_document_ancestors() {
        let html_document =
            parse_raw_html("<main id='container'><button id='button'></button></main>");
        let mut realm = Realm::new();
        register_document(&mut realm, Document::from_html_document(&html_document)).unwrap();

        assert_eq!(
            realm.evaluate_script(
                "var order = ''\n\
                 function parentCapture(event) { order = order + 'C' }\n\
                 function target(event) { order = order + 'T' }\n\
                 function parentBubble(event) { order = order + 'B' }\n\
                 document.getElementById('container').addEventListener('click', parentCapture, true)\n\
                 document.getElementById('container').addEventListener('click', parentBubble)\n\
                 document.getElementById('button').addEventListener('click', target)\n\
                 var event = Event('click')\n\
                 event.bubbles = true\n\
                 document.getElementById('button').dispatchEvent(event)\n\
                 order",
            ),
            Ok(Value::String("CTB".into()))
        );
    }

    #[test]
    fn user_click_on_element_text_targets_the_element_and_bubbles() {
        let html_document = parse_raw_html("<main><button id='btn'>Go</button></main>");
        let button = html_document.get_element_by_id("btn").unwrap();
        let text = html_document.get_node(button).unwrap().get_children()[0];
        let document = Document::from_html_document(&html_document);
        let mut realm = Realm::new();
        register_document(&mut realm, document.clone()).unwrap();
        realm
            .evaluate_script(
                "var order = ''\n\
                 function onButton(event) { order = order + event.target.getAttribute('id') }\n\
                 function onDocument(event) { order = order + 'D' }\n\
                 document.getElementById('btn').addEventListener('click', onButton)\n\
                 document.addEventListener('click', onDocument)",
            )
            .unwrap();

        assert_eq!(dispatch_click_at(&document, text), Ok(Value::Boolean(true)));
        assert_eq!(
            realm.evaluate_script("order"),
            Ok(Value::String("btnD".into()))
        );
    }

    #[test]
    fn abort_controller_removes_a_signal_bound_listener() {
        let html_document = parse_raw_html("<main></main>");
        let mut realm = Realm::new();
        register_document(&mut realm, Document::from_html_document(&html_document)).unwrap();

        assert_eq!(
            realm.evaluate_script(
                "var count = 0\n\
                 var controller = new AbortController()\n\
                 var options = Event('options')\n\
                 options.signal = controller.signal\n\
                 function callback(event) { count = count + 1 }\n\
                 document.addEventListener('ready', callback, options)\n\
                 controller.abort()\n\
                 document.dispatchEvent(Event('ready'))\n\
                 count",
            ),
            Ok(Value::Number(0.0))
        );
    }

    #[test]
    fn dispatch_event_returns_false_when_a_callback_prevents_default() {
        let document = Document::new();
        let callback = Value::Function(js::Function::from_host(
            "callback",
            Arc::new(|arguments| {
                let [Value::Object(event)] = arguments else {
                    return Err(JsError::new("event callback argument missing"));
                };
                let Some(Value::Function(prevent_default)) = event.get("preventDefault") else {
                    return Err(JsError::new("event.preventDefault() missing"));
                };
                prevent_default.call_with_this(Value::Object(event.clone()), &[])?;
                Ok(Value::Undefined)
            }),
        ));
        add_event_listener(
            &document,
            &[Value::String("ready".into()), callback.clone()],
        )
        .unwrap();
        let options = js::Object::new();
        options.set("cancelable", Value::Boolean(true));
        let event =
            event_constructor(&[Value::String("ready".into()), Value::Object(options)]).unwrap();
        assert_eq!(
            dispatch_event(&document, &[event]),
            Ok(Value::Boolean(false))
        );
        remove_event_listener(&document, &[Value::String("ready".into()), callback]).unwrap();
    }

    #[test]
    fn add_event_listener_follows_duplicate_and_option_rules() {
        let document = Document::new();
        let callback = Value::Function(js::Function::from_host(
            "callback",
            Arc::new(|_| Ok(Value::Undefined)),
        ));
        let options = js::Object::new();
        options.set("capture", Value::Boolean(true));
        options.set("once", Value::Boolean(true));
        options.set("passive", Value::Boolean(true));

        add_event_listener(
            &document,
            &[
                Value::String("ready".into()),
                callback.clone(),
                Value::Object(options),
            ],
        )
        .unwrap();
        add_event_listener(
            &document,
            &[
                Value::String("ready".into()),
                callback.clone(),
                Value::Boolean(true),
            ],
        )
        .unwrap();

        {
            let target = lock_event_target(&document.event_target);
            assert_eq!(target.listeners().len(), 1);
            assert!(target.listeners()[0].capture);
            assert_eq!(target.listeners()[0].passive, Some(true));
            assert!(target.listeners()[0].once);
        }

        let touch_callback = Value::Function(js::Function::from_host(
            "touch_callback",
            Arc::new(|_| Ok(Value::Undefined)),
        ));
        add_event_listener(
            &document,
            &[Value::String("touchstart".into()), touch_callback],
        )
        .unwrap();
        assert_eq!(
            lock_event_target(&document.event_target).listeners()[1].passive,
            Some(true)
        );
    }

    #[test]
    fn add_event_listener_ignores_null_and_aborted_callbacks() {
        let document = Document::new();
        add_event_listener(&document, &[Value::String("ready".into()), Value::Null]).unwrap();

        let signal = js::Object::new();
        signal.set("aborted", Value::Boolean(true));
        let callback = Value::Function(js::Function::from_host(
            "callback",
            Arc::new(|_| Ok(Value::Undefined)),
        ));
        let options = js::Object::new();
        options.set("signal", Value::Object(signal));
        add_event_listener(
            &document,
            &[
                Value::String("ready".into()),
                callback,
                Value::Object(options),
            ],
        )
        .unwrap();

        assert!(
            lock_event_target(&document.event_target)
                .listeners()
                .is_empty()
        );
    }
}
