//! HTML event handler IDL attributes (`el.onclick = fn`) and event handler
//! content attributes (`<button onclick="...">`).
//!
//! Each target keeps its handler values in its [`EventTarget`]. The first
//! time a handler for an event type is set, one host listener is appended to
//! the target's listener list, so handlers run in registration order relative
//! to `addEventListener` listeners, as the HTML Standard requires. Replacing
//! the handler keeps that position; setting `null` disables it.
//!
//! A handler runs with `this` bound to the event's current target and
//! receives the event. Returning `false` cancels the event, except for
//! `mouseover`, where returning `true` cancels it per the HTML Standard.
//! (`window.onerror` keeps its separate legacy five-argument handling in
//! the Window binding.)
//!
//! Limitations of content attribute handlers:
//! - They are compiled as `function (event) { ... }` in the global scope.
//!   The element, its form owner, and the document are not added to the
//!   scope chain, so bare names such as `value` or `form` inside the
//!   attribute do not resolve to element properties.
//! - They are compiled once, when the document is registered with a realm
//!   ([`install_content_attribute_handlers`]), because the engine cannot
//!   compile source while a script is running. `on*` attributes added later
//!   (by the parser for inserted markup or by `setAttribute`) are not
//!   installed, and removing an attribute does not clear its handler.

use std::sync::{Arc, Weak};

use js::{Function, JsResult, Object, ScriptEvaluator, Value};

use crate::event::{EventTarget, EventTargetRef, lock_event_target};

/// Event handler names (without the `on` prefix) of the HTML Standard's
/// `GlobalEventHandlers` mixin that this runtime exposes on elements and
/// the document.
pub(crate) const GLOBAL_EVENT_HANDLERS: &[&str] = &[
    "abort",
    "animationend",
    "animationiteration",
    "animationstart",
    "auxclick",
    "beforeinput",
    "blur",
    "cancel",
    "change",
    "click",
    "close",
    "contextmenu",
    "copy",
    "cut",
    "dblclick",
    "drag",
    "dragend",
    "dragenter",
    "dragleave",
    "dragover",
    "dragstart",
    "drop",
    "error",
    "focus",
    "focusin",
    "focusout",
    "input",
    "invalid",
    "keydown",
    "keypress",
    "keyup",
    "load",
    "mousedown",
    "mouseenter",
    "mouseleave",
    "mousemove",
    "mouseout",
    "mouseover",
    "mouseup",
    "paste",
    "pointercancel",
    "pointerdown",
    "pointerenter",
    "pointerleave",
    "pointermove",
    "pointerout",
    "pointerover",
    "pointerup",
    "reset",
    "resize",
    "scroll",
    "select",
    "submit",
    "toggle",
    "touchcancel",
    "touchend",
    "touchmove",
    "touchstart",
    "transitionend",
    "wheel",
];

/// Event handler names that `<body>` forwards to its Window
/// (`WindowEventHandlers` plus the Window-reflecting `GlobalEventHandlers`).
pub(crate) const BODY_WINDOW_HANDLERS: &[&str] = &[
    "afterprint",
    "beforeprint",
    "beforeunload",
    "blur",
    "error",
    "focus",
    "hashchange",
    "languagechange",
    "load",
    "message",
    "offline",
    "online",
    "pagehide",
    "pageshow",
    "popstate",
    "rejectionhandled",
    "resize",
    "scroll",
    "storage",
    "unhandledrejection",
    "unload",
];

/// Shared state for the handlers of one target.
#[derive(Clone)]
pub(crate) struct HandlerContext {
    target: EventTargetRef,
    evaluator: Option<ScriptEvaluator>,
}

impl HandlerContext {
    /// Creates a context for `target`, calling handlers with `evaluator`
    /// when one is available.
    pub(crate) fn new(target: EventTargetRef, evaluator: Option<ScriptEvaluator>) -> Self {
        Self { target, evaluator }
    }

    /// The current handler value for `event_type`, or `Value::Null` when
    /// unset.
    pub(crate) fn get(&self, event_type: &str) -> Value {
        lock_event_target(&self.target)
            .handlers
            .get(event_type)
            .cloned()
            .unwrap_or(Value::Null)
    }

    /// Sets the IDL attribute: functions and callable objects are stored;
    /// any other value clears the handler.
    pub(crate) fn set(&self, event_type: &str, value: Value) {
        let value = match value {
            Value::Function(_) | Value::Object(_) => value,
            _ => Value::Null,
        };
        self.store(event_type, value);
    }

    fn store(&self, event_type: &str, value: Value) {
        let mut target = lock_event_target(&self.target);
        let first = !target.handlers.contains_key(event_type);
        target.handlers.insert(event_type.to_owned(), value);
        if first {
            let listener = handler_listener(Arc::downgrade(&self.target), self.evaluator.clone());
            target.push_handler_listener(event_type, listener);
        }
    }
}

/// Compiles the body of an event handler content attribute into a function
/// taking `event`, or `None` when it cannot be compiled. Must not be called
/// while the realm is running a script (the evaluator would deadlock).
fn compile_handler(
    evaluator: Option<&ScriptEvaluator>,
    event_type: &str,
    source: &str,
) -> Option<Value> {
    let Some(evaluator) = evaluator else {
        log::debug!("on{event_type} content attribute ignored without a script evaluator");
        return None;
    };
    let wrapped = format!("(function (event) {{\n{source}\n}})");
    match evaluator.evaluate_script(&wrapped) {
        Ok(value @ Value::Function(_)) => Some(value),
        Ok(_) => None,
        Err(error) => {
            log::warn!("on{event_type} content attribute failed to compile: {error}");
            None
        }
    }
}

/// Builds the host listener that runs the current handler for an event. It
/// holds its target weakly, because the target owns the listener.
fn handler_listener(
    target: Weak<std::sync::Mutex<EventTarget>>,
    evaluator: Option<ScriptEvaluator>,
) -> Function {
    Function::from_host(
        "eventHandler",
        Arc::new(move |arguments| {
            let (Some(target), Some(Value::Object(event))) = (target.upgrade(), arguments.first())
            else {
                return Ok(Value::Undefined);
            };
            let Some(Value::String(event_type)) = event.get("type") else {
                return Ok(Value::Undefined);
            };
            let context = HandlerContext::new(target, evaluator.clone());
            let handler = context.get(&event_type);
            run_handler(&context, &handler, event, &event_type)
        }),
    )
}

/// Calls `handler` for `event` and applies the return-value cancellation rule.
fn run_handler(
    context: &HandlerContext,
    handler: &Value,
    event: &Object,
    event_type: &str,
) -> JsResult<Value> {
    let this = event.get("currentTarget").unwrap_or(Value::Undefined);
    let arguments = [Value::Object(event.clone())];
    let call = |function: &Function, receiver: Value| match &context.evaluator {
        Some(evaluator) => evaluator.call_with_this_reentrant(function, receiver, &arguments),
        None => function.call_with_this(receiver, &arguments),
    };
    let result = match handler {
        Value::Function(function) => call(function, this)?,
        Value::Object(object) => match object.get("handleEvent") {
            Some(Value::Function(function)) => call(&function, Value::Object(object.clone()))?,
            _ => return Ok(Value::Undefined),
        },
        _ => return Ok(Value::Undefined),
    };
    let cancel = if event_type == "mouseover" {
        result == Value::Boolean(true)
    } else {
        result == Value::Boolean(false)
    };
    if cancel && let Some(Value::Function(prevent)) = event.get("preventDefault") {
        prevent.call_with_this(Value::Object(event.clone()), &[])?;
    }
    Ok(Value::Undefined)
}

/// Defines `on<name>` accessors on `object` for each of `names`, backed by
/// `context`.
pub(crate) fn define_handlers(object: &Object, context: &HandlerContext, names: &[&str]) {
    for name in names {
        let event_type = (*name).to_owned();
        let getter_context = context.clone();
        let setter_context = context.clone();
        let getter_type = event_type.clone();
        object.define_accessor(
            format!("on{name}"),
            Arc::new(move || Ok(getter_context.get(&getter_type))),
            Some(Arc::new(move |value| {
                setter_context.set(&event_type, value);
                Ok(())
            })),
        );
    }
}

/// Defines `on<name>` accessors on `object` that forward to the same
/// property on `forward_to`, as `<body>` does for its Window.
pub(crate) fn define_forwarding_handlers(object: &Object, forward_to: &Object, names: &[&str]) {
    for name in names {
        let property = format!("on{name}");
        let getter_target = forward_to.clone();
        let setter_target = forward_to.clone();
        let getter_property = property.clone();
        let setter_property = property.clone();
        object.define_accessor(
            property,
            Arc::new(move || {
                Ok(getter_target
                    .get_property(&getter_property)?
                    .unwrap_or(Value::Null))
            }),
            Some(Arc::new(move |value| {
                setter_target.set_property(setter_property.clone(), value)
            })),
        );
    }
}

/// Defines `on<name>` handler accessors on a Window for every global and
/// Window event handler the Window binding does not already implement
/// (such as `onload` and `onerror`, which keep their own behavior).
pub(crate) fn define_missing_window_handlers(
    window: &Object,
    target: &EventTargetRef,
    evaluator: Option<ScriptEvaluator>,
) {
    let context = HandlerContext::new(Arc::clone(target), evaluator);
    let missing: Vec<&str> = GLOBAL_EVENT_HANDLERS
        .iter()
        .chain(BODY_WINDOW_HANDLERS)
        .copied()
        .filter(|name| !window.contains_key(&format!("on{name}")))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    define_handlers(window, &context, &missing);
}

/// Compiles every `on*` event handler content attribute in `document` and
/// installs it as the handler of its element, the document's `<body>`
/// Window-reflecting handlers (such as `onload`) going to `window`.
///
/// Call once at document registration, while no script is running.
pub(crate) fn install_content_attribute_handlers(
    document: &std::sync::Mutex<crate::document::Document>,
    window: &Object,
) {
    let (attributes, evaluator) = {
        let locked = document.lock().unwrap();
        let attributes: Vec<(html::NodeID, bool, String, String)> = locked
            .elements
            .iter()
            .flat_map(|element| {
                let is_body = element.local_name == "body";
                element.attributes.iter().filter_map(move |attribute| {
                    let event_type = attribute.get_name().strip_prefix("on")?;
                    let known = GLOBAL_EVENT_HANDLERS.contains(&event_type)
                        || (is_body && BODY_WINDOW_HANDLERS.contains(&event_type));
                    known.then(|| {
                        (
                            element.node,
                            is_body,
                            event_type.to_owned(),
                            attribute.get_value().clone(),
                        )
                    })
                })
            })
            .collect();
        (attributes, locked.event_evaluator.clone())
    };
    for (node, is_body, event_type, source) in attributes {
        let Some(handler) = compile_handler(evaluator.as_ref(), &event_type, &source) else {
            continue;
        };
        if is_body && BODY_WINDOW_HANDLERS.contains(&event_type.as_str()) {
            if let Err(error) = window.set_property(format!("on{event_type}"), handler) {
                log::warn!("body on{event_type} handler could not be installed: {error}");
            }
            continue;
        }
        let target = crate::event::event_target_for(&document.lock().unwrap(), Some(node));
        HandlerContext::new(target, evaluator.clone()).set(&event_type, handler);
    }
}
