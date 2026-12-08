//! The script-visible `Window`, `History`, and `Location` objects.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::atomic::{AtomicU32, Ordering},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use crate::crypto::register_crypto;
use crate::custom_elements::CustomElementRegistry;
use crate::event::{
    EventTarget, EventTargetRef, add_event_listener_to_target, custom_event_constructor,
    dispatch_event_target, dispatch_event_target_preserving_target,
    dispatch_event_target_with_target, event_constructor, event_object,
    hashchange_event_constructor, remove_event_listener_from_target,
};
use js::{Function, JsError, JsResult, Object, Realm, Value};
use net::Url;
use security::RendererSecurityContext;

use crate::timer::{TimerId, TimerQueue};

#[derive(Clone)]
enum TimerHandler {
    Callback(Function),
    Source(String),
}

#[derive(Clone)]
struct TimerCallback {
    handler: TimerHandler,
    arguments: Vec<Value>,
    repeat: bool,
    nesting_level: u32,
}

/// Per-Window state for the page `load` event.
#[derive(Default)]
struct WindowLoadState {
    /// The current `window.onload` event handler, if any.
    onload: Option<Function>,
    /// Whether the load event has already been dispatched.
    fired: bool,
}

/// Per-Window state for the `beforeunload` event handler attribute.
#[derive(Default)]
struct WindowBeforeunloadState {
    /// The current `window.onbeforeunload` event handler, if any.
    handler: Option<Function>,
}

/// Per-Window state for the page `unload` event.
#[derive(Default)]
struct WindowUnloadState {
    /// The current `window.onunload` event handler, if any.
    onunload: Option<Function>,
    /// Whether the unload event has already been dispatched.
    fired: bool,
}

/// Per-Window state for the `popstate` event handler attribute.
#[derive(Default)]
struct WindowPopstateState {
    /// The current `window.onpopstate` event handler, if any.
    handler: Option<Function>,
}

/// Per-Window state for the `hashchange` event handler attribute.
#[derive(Default)]
struct WindowHashchangeState {
    /// The current `window.onhashchange` event handler, if any.
    handler: Option<Function>,
}

/// Per-Window state for the `keydown` event handler attribute.
#[derive(Default)]
struct WindowKeydownState {
    /// The current `window.onkeydown` event handler, if any.
    handler: Option<Function>,
}

/// Per-Window state for the `keyup` event handler attribute.
#[derive(Default)]
struct WindowKeyupState {
    /// The current `window.onkeyup` event handler, if any.
    handler: Option<Function>,
}

#[allow(clippy::too_many_arguments)]
fn keyboard_event(
    event_type: &str,
    key: &str,
    code: &str,
    location: u32,
    ctrl_key: bool,
    shift_key: bool,
    alt_key: bool,
    meta_key: bool,
    repeat: bool,
) -> Object {
    let event = event_object(event_type.into(), true, true);
    event.set("key", Value::String(key.into()));
    event.set("code", Value::String(code.into()));
    event.set("location", Value::Number(location as f64));
    event.set("ctrlKey", Value::Boolean(ctrl_key));
    event.set("shiftKey", Value::Boolean(shift_key));
    event.set("altKey", Value::Boolean(alt_key));
    event.set("metaKey", Value::Boolean(meta_key));
    event.set("repeat", Value::Boolean(repeat));
    event.set("isComposing", Value::Boolean(false));
    event.set("view", Value::Null);
    event.set("detail", Value::Number(0.0));
    event.set("which", Value::Number(0.0));
    event.set("keyCode", Value::Number(0.0));
    event.set("charCode", Value::Number(0.0));
    event.set_method(
        "getModifierState",
        Arc::new(move |arguments| {
            let modifier = arguments.first().map_or_else(String::new, Value::to_string);
            let active = match modifier.as_str() {
                "Control" => ctrl_key,
                "Shift" => shift_key,
                "Alt" => alt_key,
                "Meta" => meta_key,
                _ => false,
            };
            Ok(Value::Boolean(active))
        }),
    );
    event
}

/// Implements the callable subset of the UI Events `KeyboardEvent` constructor.
fn keyboard_event_constructor(arguments: &[Value]) -> JsResult<Value> {
    let event_type = arguments.first().map_or_else(String::new, Value::to_string);
    let options = match arguments.get(1) {
        Some(Value::Object(options) | Value::Array(options)) => Some(options),
        _ => None,
    };
    let string = |name: &str| {
        options
            .and_then(|options| options.get(name))
            .map_or_else(String::new, |value| value.to_string())
    };
    let number = |name: &str| {
        options
            .and_then(|options| options.get(name))
            .and_then(|value| match value {
                Value::Number(value) => Some(value as u32),
                _ => None,
            })
            .unwrap_or(0)
    };
    let boolean = |name: &str| {
        options
            .and_then(|options| options.get(name))
            .is_some_and(|value| matches!(value, Value::Boolean(true)))
    };
    let event = keyboard_event(
        &event_type,
        &string("key"),
        &string("code"),
        number("location"),
        boolean("ctrlKey"),
        boolean("shiftKey"),
        boolean("altKey"),
        boolean("metaKey"),
        boolean("repeat"),
    );
    event.set("type", Value::String(event_type));
    event.set("isComposing", Value::Boolean(boolean("isComposing")));
    Ok(Value::Object(event))
}

/// Per-Window state for the `scroll` event handler attribute.
#[derive(Default)]
struct WindowScrollState {
    /// The current `window.onscroll` event handler, if any.
    handler: Option<Function>,
}

/// Per-Window state for the `resize` event handler attribute.
#[derive(Default)]
struct WindowResizeState {
    /// The current `window.onresize` event handler, if any.
    handler: Option<Function>,
}

/// Per-Window state for the `click` event handler attribute.
#[derive(Default)]
struct WindowClickState {
    /// The current `window.onclick` event handler, if any.
    handler: Option<Function>,
}

fn dispatch_load_event(
    window: &Object,
    event_target: &EventTargetRef,
    state: &Mutex<WindowLoadState>,
) -> JsResult<()> {
    {
        let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.fired {
            return Ok(());
        }
        state.fired = true;
    }

    let options = Object::new();
    options.set("bubbles", Value::Boolean(false));
    options.set("cancelable", Value::Boolean(false));
    let Value::Object(event) =
        event_constructor(&[Value::String("load".into()), Value::Object(options)])?
    else {
        return Err(JsError::runtime(
            "load event constructor returned a non-object",
        ));
    };
    // HTML: the Window's load event targets the Document.
    let target = window
        .get("document")
        .filter(|value| matches!(value, Value::Object(_) | Value::Array(_)))
        .unwrap_or_else(|| Value::Object(window.clone()));
    dispatch_event_target_with_target(event_target, window, target, &[Value::Object(event)])?;
    Ok(())
}

/// Dispatches a cancelable HTML `beforeunload` event on a Window.
fn dispatch_beforeunload_event(window: &Object, event_target: &EventTargetRef) -> JsResult<bool> {
    let event = event_object("beforeunload".into(), false, true);
    let return_value = Arc::new(Mutex::new(String::new()));
    let return_value_for_get = Arc::clone(&return_value);
    let return_value_for_set = Arc::clone(&return_value);
    event.define_accessor(
        "returnValue",
        Arc::new(move || {
            Ok(Value::String(
                return_value_for_get
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone(),
            ))
        }),
        Some(Arc::new(move |value| {
            *return_value_for_set
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = value.to_string();
            Ok(())
        })),
    );
    let result = dispatch_event_target(event_target, window, &[Value::Object(event.clone())])?;
    if !return_value
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .is_empty()
    {
        return Ok(false);
    }
    match result {
        Value::Boolean(allowed) => Ok(allowed),
        _ => Err(JsError::runtime(
            "beforeunload event dispatcher returned a non-boolean",
        )),
    }
}

fn dispatch_unload_event(
    window: &Object,
    event_target: &EventTargetRef,
    state: &Mutex<WindowUnloadState>,
) -> JsResult<()> {
    {
        let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.fired {
            return Ok(());
        }
        state.fired = true;
    }

    let event = event_object("unload".into(), false, false);
    dispatch_event_target(event_target, window, &[Value::Object(event)])?;
    Ok(())
}

struct AnimationFrameCallbacks {
    next_id: u32,
    callbacks: Vec<(u32, Function)>,
    time_origin: Instant,
}

/// The monotonic clock exposed through the High Resolution Time API.
///
/// `time_origin` is captured once for a Window, so `now()` remains a duration
/// from the same navigation-specific origin even if the system wall clock is
/// adjusted after the Window is created.
struct PerformanceClock {
    time_origin: Instant,
    time_origin_timestamp_ms: f64,
}

impl PerformanceClock {
    fn new() -> Self {
        let time_origin = Instant::now();
        let time_origin_timestamp_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
            .as_secs_f64()
            * 1000.0;
        Self {
            time_origin,
            time_origin_timestamp_ms,
        }
    }

    fn now(&self) -> f64 {
        self.time_origin.elapsed().as_secs_f64() * 1000.0
    }
}

impl AnimationFrameCallbacks {
    fn new() -> Self {
        Self {
            next_id: 0,
            callbacks: Vec::new(),
            time_origin: Instant::now(),
        }
    }

    fn request(&mut self, function: Function) -> u32 {
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        self.callbacks.push((id, function));
        id
    }

    fn cancel(&mut self, id: u32) {
        self.callbacks.retain(|(callback_id, _)| *callback_id != id);
    }

    fn take_for_frame(&mut self, now: Instant) -> (f64, Vec<u32>) {
        let timestamp = now
            .saturating_duration_since(self.time_origin)
            .as_secs_f64()
            * 1000.0;
        let handles = self.callbacks.iter().map(|(id, _)| *id).collect();
        (timestamp, handles)
    }

    fn take_callback(&mut self, id: u32) -> Option<Function> {
        let index = self
            .callbacks
            .iter()
            .position(|(callback_id, _)| *callback_id == id)?;
        Some(self.callbacks.remove(index).1)
    }
}

struct WindowTimers {
    queue: TimerQueue,
    callbacks: HashMap<TimerId, TimerCallback>,
}

struct MicrotaskQueue {
    callbacks: VecDeque<Function>,
}

struct MessageQueue {
    messages: VecDeque<Value>,
}

struct HashchangeQueue {
    events: VecDeque<(Url, Url)>,
}

impl MicrotaskQueue {
    fn new() -> Self {
        Self {
            callbacks: VecDeque::new(),
        }
    }

    fn enqueue(&mut self, callback: Function) {
        self.callbacks.push_back(callback);
    }

    fn dequeue(&mut self) -> Option<Function> {
        self.callbacks.pop_front()
    }
}

impl MessageQueue {
    fn new() -> Self {
        Self {
            messages: VecDeque::new(),
        }
    }
}

impl HashchangeQueue {
    fn new() -> Self {
        Self {
            events: VecDeque::new(),
        }
    }
}

fn drain_microtasks(queue: &Arc<Mutex<MicrotaskQueue>>, evaluator: &js::ScriptEvaluator) -> usize {
    let mut completed = 0;
    loop {
        let callback = queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .dequeue();
        let Some(callback) = callback else {
            break;
        };
        if let Err(error) = evaluator.call(&callback, &[]) {
            log::warn!("window microtask callback threw: {error}");
        }
        completed += 1;
    }
    completed
}

impl WindowTimers {
    fn new() -> Self {
        Self {
            queue: TimerQueue::new(),
            callbacks: HashMap::new(),
        }
    }

    fn set_interval(
        &mut self,
        function: Function,
        delay_ms: u64,
        arguments: Vec<Value>,
    ) -> TimerId {
        let id = self.queue.schedule_interval(delay_ms);
        self.callbacks.insert(
            id,
            TimerCallback {
                handler: TimerHandler::Callback(function),
                arguments,
                repeat: true,
                nesting_level: 1,
            },
        );
        id
    }

    fn clear_interval(&mut self, id: TimerId) -> bool {
        self.callbacks.remove(&id);
        self.queue.cancel(id)
    }

    fn set_timeout(
        &mut self,
        handler: TimerHandler,
        delay_ms: u64,
        arguments: Vec<Value>,
        nesting_level: u32,
    ) -> TimerId {
        let id = self.queue.schedule(delay_ms);
        self.callbacks.insert(
            id,
            TimerCallback {
                handler,
                arguments,
                repeat: false,
                nesting_level,
            },
        );
        id
    }

    fn take_due(&mut self, now: Instant) -> Option<(TimerId, TimerCallback)> {
        let id = self.queue.pop_due(now)?;
        let callback = self.callbacks.get(&id)?.clone();
        if !callback.repeat {
            self.callbacks.remove(&id);
        }
        Some((id, callback))
    }
}

fn timer_delay(value: Option<&Value>) -> JsResult<u64> {
    let number = match value {
        None | Some(Value::Undefined) | Some(Value::Null) => 0.0,
        Some(Value::Number(value)) => *value,
        Some(Value::Boolean(value)) => f64::from(*value),
        Some(Value::String(value)) => value.trim().parse::<f64>().unwrap_or(f64::NAN),
        Some(_) => return Err(JsError::runtime("timer delay must be a number")),
    };
    if number.is_nan() || number <= 0.0 {
        return Ok(0);
    }
    Ok(number.min(u64::MAX as f64).trunc() as u64)
}

fn timer_id(value: Option<&Value>) -> Option<TimerId> {
    let number = match value? {
        Value::Undefined | Value::Null => 0.0,
        Value::Boolean(value) => f64::from(*value),
        Value::Number(value) => *value,
        Value::String(value) => value.trim().parse::<f64>().unwrap_or(f64::NAN),
        Value::Function(_) | Value::Object(_) | Value::Array(_) => return None,
    };
    if !number.is_finite() || number <= 0.0 {
        return None;
    }
    Some(TimerId(number.trunc().min(u32::MAX as f64) as u32))
}

#[derive(Clone, Debug)]
struct HistoryEntry {
    url: Url,
    state: Value,
}

#[derive(Debug)]
struct SessionHistory {
    entries: Vec<HistoryEntry>,
    current: usize,
}

impl SessionHistory {
    fn new(url: &str) -> JsResult<Self> {
        Ok(Self {
            entries: vec![HistoryEntry {
                url: Url::parse(url).map_err(|error| JsError::runtime(error.to_string()))?,
                state: Value::Null,
            }],
            current: 0,
        })
    }

    fn current(&self) -> &HistoryEntry {
        &self.entries[self.current]
    }
}

fn lock_history(history: &Mutex<SessionHistory>) -> std::sync::MutexGuard<'_, SessionHistory> {
    history.lock().unwrap_or_else(PoisonError::into_inner)
}

fn clone_for_storage(value: &Value) -> JsResult<Value> {
    structured_clone_value(value, &mut Vec::new())
}

fn data_clone_error(message: impl Into<String>) -> JsError {
    let message = message.into();
    let exception = Object::new();
    exception.set("name", Value::String("DataCloneError".into()));
    exception.set("message", Value::String(message));
    exception.set("code", Value::Number(25.0));
    JsError::thrown(Value::Object(exception))
}

fn type_error(message: impl Into<String>) -> JsError {
    let exception = Object::new();
    exception.set("name", Value::String("TypeError".into()));
    exception.set("message", Value::String(message.into()));
    JsError::thrown(Value::Object(exception))
}

fn structured_clone_value(value: &Value, memory: &mut Vec<(Object, Object)>) -> JsResult<Value> {
    match value {
        Value::Undefined
        | Value::Null
        | Value::Boolean(_)
        | Value::Number(_)
        | Value::String(_) => Ok(value.clone()),
        Value::Function(_) => Err(data_clone_error("functions cannot be cloned")),
        Value::Object(source) | Value::Array(source) => {
            if let Some((_, cloned)) = memory.iter().find(|(original, _)| original == source) {
                return Ok(if matches!(value, Value::Array(_)) {
                    Value::Array(cloned.clone())
                } else {
                    Value::Object(cloned.clone())
                });
            }

            let cloned = Object::new();
            memory.push((source.clone(), cloned.clone()));
            for key in source.keys() {
                if let Some(property) = source.get_property(&key)? {
                    cloned.set(key, structured_clone_value(&property, memory)?);
                }
            }
            Ok(if matches!(value, Value::Array(_)) {
                Value::Array(cloned)
            } else {
                Value::Object(cloned)
            })
        }
    }
}

fn structured_clone(value: &Value, options: Option<&Value>) -> JsResult<Value> {
    if let Some(Value::Object(options) | Value::Array(options)) = options
        && let Some(transfer) = options.get_property("transfer")?
    {
        match transfer {
            Value::Undefined | Value::Null => {}
            Value::Array(transfer) => {
                if transfer
                    .get_own("length")
                    .is_some_and(|length| matches!(length, Value::Number(number) if number > 0.0))
                {
                    return Err(data_clone_error(
                        "transferring objects is not supported by this runtime",
                    ));
                }
            }
            _ => return Err(type_error("structuredClone transfer must be an array")),
        }
    }
    structured_clone_value(value, &mut Vec::new())
}

fn resolve_history_url(base: &Url, requested: Option<&Value>) -> JsResult<Url> {
    let Some(requested) = requested else {
        return Ok(base.clone());
    };
    if matches!(requested, Value::Null | Value::Undefined) {
        return Ok(base.clone());
    }
    let Value::String(requested) = requested else {
        return Err(JsError::runtime("history URL must be a string or null"));
    };
    if requested.is_empty() {
        return Ok(base.clone());
    }
    let resolved = base
        .join(requested)
        .map_err(|error| JsError::runtime(format!("invalid history URL: {error}")))?;
    if resolved.origin() != base.origin() {
        return Err(JsError::runtime(
            "history URL must have the same origin as the document",
        ));
    }
    Ok(resolved)
}

fn sync_history_properties(
    history: &Object,
    location: &Object,
    window: &Object,
    session: &SessionHistory,
) {
    history.set("length", Value::Number(session.entries.len() as f64));
    let href = session.current().url.as_str().to_owned();
    location.set("href", Value::String(href.clone()));
    if let Some(Value::Function(sync)) = window.get("__syncLocation")
        && let Err(error) = sync.call(&[Value::String(href)])
    {
        log::warn!("failed to synchronize the live Location: {error}");
    }
}

fn invoke_popstate(window: &Object, event_target: &EventTargetRef, state: &Value) {
    let event = Object::new();
    event.set("type", Value::String("popstate".into()));
    // PopStateEvent.state is a copy of the entry's structured-cloned state;
    // mutations made by the handler must not mutate session history.
    event.set("state", clone_for_storage(state).unwrap_or(Value::Null));
    event.set("hasUAVisualTransition", Value::Boolean(false));
    event.set("bubbles", Value::Boolean(false));
    event.set("cancelable", Value::Boolean(false));
    event.set("target", Value::Object(window.clone()));
    event.set("currentTarget", Value::Object(window.clone()));

    if let Err(error) = dispatch_event_target(event_target, window, &[Value::Object(event.clone())])
    {
        log::warn!("popstate event dispatch failed: {error}");
    }
}

fn invoke_hashchange(window: &Object, event_target: &EventTargetRef, old_url: &Url, new_url: &Url) {
    let event = event_object("hashchange".into(), false, false);
    event.set("oldURL", Value::String(old_url.as_str().to_owned()));
    event.set("newURL", Value::String(new_url.as_str().to_owned()));

    if let Err(error) = dispatch_event_target(event_target, window, &[Value::Object(event)]) {
        log::warn!("hashchange event dispatch failed: {error}");
    }
}

fn queue_hashchange(queue: &Mutex<HashchangeQueue>, old_url: Url, new_url: Url) {
    queue
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .events
        .push_back((old_url, new_url));
}

fn message_target_origin(arguments: &[Value]) -> JsResult<String> {
    let target = match arguments.get(1) {
        None | Some(Value::Undefined) => "/".to_owned(),
        Some(Value::String(target)) => target.clone(),
        Some(Value::Object(options) | Value::Array(options)) => {
            match options.get_property("targetOrigin")? {
                None | Some(Value::Undefined) => "/".to_owned(),
                Some(Value::String(target)) => target,
                _ => return Err(type_error("targetOrigin must be a string")),
            }
        }
        _ => {
            return Err(type_error(
                "targetOrigin must be a string or options object",
            ));
        }
    };
    if target == "*" || target == "/" || target == "null" {
        return Ok(target);
    }
    let parsed = Url::parse(&target)
        .map_err(|_| type_error("targetOrigin must be an origin, '*' or '/'"))?;
    let origin = parsed.origin().ascii_serialization();
    let origin_with_slash = format!("{origin}/");
    if parsed.as_str() != origin && parsed.as_str() != origin_with_slash {
        return Err(type_error("targetOrigin must be an origin, '*' or '/'"));
    }
    Ok(origin)
}

fn message_origin(window: &Object) -> String {
    window
        .get("__postMessageOrigin")
        .and_then(|value| match value {
            Value::String(origin) => Some(origin),
            _ => None,
        })
        .unwrap_or_else(|| "null".into())
}

fn invoke_message(window: &Object, event_target: &EventTargetRef, data: Value, origin: String) {
    let event = event_object("message".into(), false, false);
    event.set("data", data);
    event.set("origin", Value::String(origin));
    event.set("source", Value::Object(window.clone()));
    event.set("lastEventId", Value::String(String::new()));
    event.set("ports", Value::Array(Object::new()));
    event.set("target", Value::Object(window.clone()));
    event.set("currentTarget", Value::Object(window.clone()));

    if let Err(error) = dispatch_event_target(event_target, window, &[Value::Object(event.clone())])
    {
        log::warn!("message event dispatch failed: {error}");
    }
    if !matches!(
        event.get("__stopImmediatePropagation"),
        Some(Value::Boolean(true))
    ) && let Some(Value::Function(callback)) = window.get("onmessage")
    {
        event.set("currentTarget", Value::Object(window.clone()));
        event.set("eventPhase", Value::Number(2.0));
        let evaluator = event_target
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .evaluator
            .clone();
        let result = evaluator.map_or_else(
            || {
                callback.call_with_this(
                    Value::Object(window.clone()),
                    &[Value::Object(event.clone())],
                )
            },
            |evaluator| {
                evaluator.call_with_this_reentrant(
                    &callback,
                    Value::Object(window.clone()),
                    &[Value::Object(event.clone())],
                )
            },
        );
        if let Err(error) = result {
            log::warn!("message event handler threw: {error}");
        }
    }
    event.set("eventPhase", Value::Number(0.0));
    event.set("currentTarget", Value::Null);
}

/// The viewport dimensions exposed to a script-visible Window.
///
/// Dimensions are CSS pixels, matching CSSOM View. A viewport is optional
/// because a Window without an associated viewport must report zero for
/// `innerWidth` and `innerHeight`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewportSize {
    /// The viewport width in CSS pixels.
    pub width: u32,
    /// The viewport height in CSS pixels.
    pub height: u32,
}

#[derive(Clone, Copy)]
struct MediaState {
    viewport: Option<ViewportSize>,
    device_pixel_ratio: f64,
    display_state: &'static str,
    resizable: bool,
}

fn media_state(viewport: Option<ViewportSize>, device_pixel_ratio: f64) -> MediaState {
    MediaState {
        viewport,
        device_pixel_ratio,
        display_state: "normal",
        resizable: true,
    }
}

fn css_length(value: &str) -> Option<f64> {
    value.trim().strip_suffix("px")?.trim().parse().ok()
}

fn css_resolution(value: &str) -> Option<f64> {
    let value = value.trim();
    if let Some(value) = value.strip_suffix("dppx") {
        return value.trim().parse().ok();
    }
    if let Some(value) = value.strip_suffix("dpi") {
        return value.trim().parse::<f64>().ok().map(|value| value / 96.0);
    }
    if let Some(value) = value.strip_suffix("dpcm") {
        return value
            .trim()
            .parse::<f64>()
            .ok()
            .map(|value| value * 2.54 / 96.0);
    }
    None
}

fn media_feature(feature: &str, state: MediaState) -> bool {
    let Some((name, value)) = feature.split_once(':') else {
        return feature.trim() == "resizable" && state.resizable;
    };
    let name = name.trim().to_ascii_lowercase();
    let value = value.trim().to_ascii_lowercase();
    let width = state.viewport.map_or(0.0, |viewport| viewport.width as f64);
    let height = state
        .viewport
        .map_or(0.0, |viewport| viewport.height as f64);
    match name.as_str() {
        "width" => css_length(&value).is_some_and(|expected| width == expected),
        "min-width" => css_length(&value).is_some_and(|expected| width >= expected),
        "max-width" => css_length(&value).is_some_and(|expected| width <= expected),
        "height" => css_length(&value).is_some_and(|expected| height == expected),
        "min-height" => css_length(&value).is_some_and(|expected| height >= expected),
        "max-height" => css_length(&value).is_some_and(|expected| height <= expected),
        "resolution" => css_resolution(&value)
            .is_some_and(|expected| (state.device_pixel_ratio - expected).abs() < f64::EPSILON),
        "min-resolution" => {
            css_resolution(&value).is_some_and(|expected| state.device_pixel_ratio >= expected)
        }
        "max-resolution" => {
            css_resolution(&value).is_some_and(|expected| state.device_pixel_ratio <= expected)
        }
        "orientation" => match value.as_str() {
            "portrait" => height >= width,
            "landscape" => width > height,
            _ => false,
        },
        "display-state" => value == state.display_state,
        "resizable" => match value.as_str() {
            "true" => state.resizable,
            "false" => !state.resizable,
            _ => false,
        },
        _ => false,
    }
}

fn media_query_matches(query: &str, state: MediaState) -> bool {
    query.split(',').any(|query| {
        let mut query = query.trim().to_ascii_lowercase();
        let negated = query.strip_prefix("not ").is_some();
        if negated {
            query = query[4..].trim().to_owned();
        }
        if let Some(rest) = query.strip_prefix("only ") {
            query = rest.trim().to_owned();
        }
        let mut parts = query.split(" and ");
        let first = parts.next().unwrap_or_default().trim();
        let (media_type, first_feature) = if first.starts_with('(') {
            ("", Some(first))
        } else {
            (first, None)
        };
        let mut matches = media_type.is_empty() || media_type == "all" || media_type == "screen";
        if media_type == "print" || (!media_type.is_empty() && !matches) {
            matches = false;
        }
        for part in first_feature.into_iter().chain(parts) {
            let feature = part
                .trim()
                .strip_prefix('(')
                .and_then(|value| value.strip_suffix(')'));
            matches &= feature.is_some_and(|feature| media_feature(feature.trim(), state));
        }
        if negated { !matches } else { matches }
    })
}

fn media_query_list(query: &str, state: MediaState) -> Object {
    let media = if query.trim().is_empty() {
        "not all".to_owned()
    } else {
        query.trim().to_owned()
    };
    let list = Object::new();
    list.set_read_only("media", Value::String(media.clone()));
    list.set_read_only(
        "matches",
        Value::Boolean(media_query_matches(&media, state)),
    );
    list.set("__query", Value::String(media));
    list.set("__listeners", Value::Object(Object::new()));
    list.set("onchange", Value::Null);
    list
}

fn dispatch_media_query_change(list: &Object, matches: bool, evaluator: &js::ScriptEvaluator) {
    let media = list.get("media").unwrap_or(Value::String(String::new()));
    let event = Object::new();
    event.set("type", Value::String("change".into()));
    event.set("media", media);
    event.set("matches", Value::Boolean(matches));
    event.set("bubbles", Value::Boolean(false));
    event.set("cancelable", Value::Boolean(false));
    event.set("target", Value::Object(list.clone()));
    event.set("currentTarget", Value::Object(list.clone()));
    let mut callbacks = Vec::new();
    if let Some(Value::Object(listeners)) = list.get("__listeners") {
        for index in 0..listeners.len() {
            if let Some(callback) = listeners.get(&index.to_string()) {
                callbacks.push(callback);
            }
        }
    }
    if let Some(callback) = list.get("onchange") {
        callbacks.push(callback);
    }
    for callback in callbacks {
        let result = match callback {
            Value::Function(callback) => evaluator.call_with_this_reentrant(
                &callback,
                Value::Object(list.clone()),
                &[Value::Object(event.clone())],
            ),
            Value::Object(callback) => match callback.get("handleEvent") {
                Some(Value::Function(handle_event)) => evaluator.call_with_this_reentrant(
                    &handle_event,
                    Value::Object(callback.clone()),
                    &[Value::Object(event.clone())],
                ),
                _ => Ok(Value::Undefined),
            },
            _ => Ok(Value::Undefined),
        };
        if let Err(error) = result {
            log::warn!("MediaQueryList change listener threw: {error}");
        }
    }
}

fn update_media_query_lists(window: &Object, state: MediaState, evaluator: &js::ScriptEvaluator) {
    let Some(Value::Object(lists)) = window.get("__mediaQueryLists") else {
        return;
    };
    for index in 0..lists.len() {
        let Some(Value::Object(list)) = lists.get(&index.to_string()) else {
            continue;
        };
        let Some(Value::String(query)) = list.get("__query") else {
            continue;
        };
        let matches = media_query_matches(&query, state);
        let old_matches = matches!(list.get("matches"), Some(Value::Boolean(true)));
        if matches != old_matches {
            list.update_read_only("matches", Value::Boolean(matches));
            dispatch_media_query_change(&list, matches, evaluator);
        }
    }
}

fn register_window_object(
    realm: &mut Realm,
    initial_url: &str,
    device_pixel_ratio: f64,
    viewport: Option<ViewportSize>,
    allow_string_compilation: bool,
) -> JsResult<Object> {
    let window = match realm.registered_global_value("window") {
        Some(Value::Object(window)) => window,
        _ => Object::new(),
    };
    if let Some(console) = realm.registered_global_value("console") {
        window.set("console", console);
    }
    let self_window = window.clone();
    let navigator = Object::new();
    navigator.set_read_only("userAgent", Value::String(common::USER_AGENT.into()));
    navigator.set_read_only(
        "language",
        Value::String(common::locale::user_language().into()),
    );
    let languages = Object::new();
    let user_languages = common::locale::user_languages();
    for (index, language) in user_languages.iter().enumerate() {
        languages.set(index.to_string(), Value::String(language.clone()));
    }
    languages.set("length", Value::Number(user_languages.len() as f64));
    navigator.set_read_only("languages", Value::Array(languages));
    let navigator_for_window = navigator.clone();
    let history = Object::new();
    let location = Object::new();
    let session = Arc::new(Mutex::new(SessionHistory::new(initial_url)?));
    let evaluator = realm.script_evaluator();
    let custom_elements = match realm.registered_global_value("customElements") {
        Some(Value::Object(registry)) => registry,
        _ => CustomElementRegistry::new_with_evaluator(Some(evaluator.clone())).object(),
    };
    let timers = Arc::new(Mutex::new(WindowTimers::new()));
    let microtasks = Arc::new(Mutex::new(MicrotaskQueue::new()));
    let messages = Arc::new(Mutex::new(MessageQueue::new()));
    let hashchange_events = Arc::new(Mutex::new(HashchangeQueue::new()));
    let event_target: EventTargetRef = Arc::new(Mutex::new(EventTarget::default()));
    let animation_frames = Arc::new(Mutex::new(AnimationFrameCallbacks::new()));
    let load_state = Arc::new(Mutex::new(WindowLoadState::default()));
    let beforeunload_state = Arc::new(Mutex::new(WindowBeforeunloadState::default()));
    let unload_state = Arc::new(Mutex::new(WindowUnloadState::default()));
    let scroll_state = Arc::new(Mutex::new(WindowScrollState::default()));
    let resize_state = Arc::new(Mutex::new(WindowResizeState::default()));
    let click_state = Arc::new(Mutex::new(WindowClickState::default()));
    let performance = Object::new();
    let performance_clock = Arc::new(PerformanceClock::new());
    event_target
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .evaluator = Some(evaluator.clone());
    let timer_this = Value::Object(window.clone());
    let nesting_context = Arc::new(AtomicU32::new(0));

    window.set_method(
        "self",
        Arc::new(move |_| Ok(Value::Object(self_window.clone()))),
    );
    window.set_method(
        "navigator",
        Arc::new(move |_| Ok(Value::Object(navigator_for_window.clone()))),
    );
    // A Window without an associated Document has no selection. Document
    // registration replaces this with the document's singleton Selection.
    window.set_method("getSelection", Arc::new(|_| Ok(Value::Null)));
    window.set("customElements", Value::Object(custom_elements.clone()));
    let url_constructor = Function::from_host_constructor(
        "URL",
        Arc::new(|_| Err(JsError::runtime("URL constructor requires 'new'"))),
        Arc::new(|arguments| {
            let input = arguments
                .first()
                .map(Value::to_string)
                .ok_or_else(|| JsError::runtime("URL requires an input"))?;
            let parsed = match arguments.get(1) {
                Some(base) => Url::parse(&base.to_string()).and_then(|base| base.join(&input)),
                None => Url::parse(&input),
            }
            .map_err(|error| JsError::runtime(format!("Invalid URL: {error}")))?;
            let object = Object::new();
            object.set_read_only("href", Value::String(parsed.as_str().into()));
            object.set_read_only(
                "origin",
                Value::String(parsed.origin().ascii_serialization()),
            );
            object.set_read_only("protocol", Value::String(format!("{}:", parsed.scheme())));
            let host = parsed.host_str().unwrap_or_default();
            let host = parsed
                .port()
                .map_or_else(|| host.to_owned(), |port| format!("{host}:{port}"));
            object.set_read_only("host", Value::String(host));
            object.set_read_only("pathname", Value::String(parsed.path().into()));
            object.set_read_only(
                "search",
                Value::String(parsed.query().map_or(String::new(), |q| format!("?{q}"))),
            );
            object.set_read_only(
                "hash",
                Value::String(parsed.fragment().map_or(String::new(), |f| format!("#{f}"))),
            );
            Ok(Value::Object(object))
        }),
    );
    window.set_read_only("URL", Value::Function(url_constructor.clone()));
    realm.register_global_value("URL", Value::Function(url_constructor))?;
    let params_constructor = Function::from_host_constructor(
        "URLSearchParams",
        Arc::new(|_| {
            Err(JsError::runtime(
                "URLSearchParams constructor requires 'new'",
            ))
        }),
        Arc::new(|arguments| {
            let query = arguments.first().map(Value::to_string).unwrap_or_default();
            let query = query.strip_prefix('?').unwrap_or(&query);
            let entries = Arc::new(Mutex::new(
                query
                    .split('&')
                    .filter(|part| !part.is_empty())
                    .map(|part| {
                        let (name, value) = part.split_once('=').unwrap_or((part, ""));
                        (decode_form_component(name), decode_form_component(value))
                    })
                    .collect::<Vec<_>>(),
            ));
            let object = Object::new();
            let entries_for_get = entries.clone();
            object.set_method(
                "get",
                Arc::new(move |args| {
                    let name = args.first().map(Value::to_string).unwrap_or_default();
                    Ok(entries_for_get
                        .lock()
                        .unwrap()
                        .iter()
                        .find(|(key, _)| *key == name)
                        .map_or(Value::Null, |(_, value)| Value::String(value.clone())))
                }),
            );
            let entries_for_has = entries.clone();
            object.set_method(
                "has",
                Arc::new(move |args| {
                    let name = args.first().map(Value::to_string).unwrap_or_default();
                    Ok(Value::Boolean(
                        entries_for_has
                            .lock()
                            .unwrap()
                            .iter()
                            .any(|(key, _)| *key == name),
                    ))
                }),
            );
            let entries_for_append = entries.clone();
            object.set_method(
                "append",
                Arc::new(move |args| {
                    if args.len() < 2 {
                        return Err(JsError::runtime("append requires a name and value"));
                    }
                    entries_for_append
                        .lock()
                        .unwrap()
                        .push((args[0].to_string(), args[1].to_string()));
                    Ok(Value::Undefined)
                }),
            );
            let entries_for_set = entries.clone();
            object.set_method(
                "set",
                Arc::new(move |args| {
                    if args.len() < 2 {
                        return Err(JsError::runtime("set requires a name and value"));
                    }
                    let name = args[0].to_string();
                    let value = args[1].to_string();
                    let mut entries = entries_for_set.lock().unwrap();
                    let first = entries.iter().position(|(key, _)| *key == name);
                    entries.retain(|(key, _)| *key != name);
                    let length = entries.len();
                    entries.insert(first.unwrap_or(length).min(length), (name, value));
                    Ok(Value::Undefined)
                }),
            );
            let entries_for_delete = entries.clone();
            object.set_method(
                "delete",
                Arc::new(move |args| {
                    let name = args.first().map(Value::to_string).unwrap_or_default();
                    entries_for_delete
                        .lock()
                        .unwrap()
                        .retain(|(key, _)| *key != name);
                    Ok(Value::Undefined)
                }),
            );
            object.set_method(
                "toString",
                Arc::new(move |_| {
                    let query = entries
                        .lock()
                        .unwrap()
                        .iter()
                        .map(|(key, value)| {
                            format!(
                                "{}={}",
                                encode_form_component(key),
                                encode_form_component(value)
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("&");
                    Ok(Value::String(query))
                }),
            );
            Ok(Value::Object(object))
        }),
    );
    window.set_read_only(
        "URLSearchParams",
        Value::Function(params_constructor.clone()),
    );
    realm.register_global_value("URLSearchParams", Value::Function(params_constructor))?;
    crate::headers::register(realm, &window)?;
    crate::response::register(realm, &window)?;
    if let Some(console) = realm.registered_global_value("console") {
        window.set_read_only("console", console);
    }
    // HTML's structured cloning API deep-copies primitives, plain objects,
    // and arrays, preserving cycles and repeated references. This runtime
    // does not represent the standard's built-in serializable types (such as
    // Date, Map, Set, RegExp, or ArrayBuffer); functions and those values
    // cannot be cloned. Empty transfer lists work, but transferring resources
    // is unsupported because the runtime has no transferable value types.
    window.set_method(
        "structuredClone",
        Arc::new(|arguments| {
            let [value, options @ ..] = arguments else {
                return Err(type_error("structuredClone() requires a value"));
            };
            structured_clone(value, options.first())
        }),
    );
    register_crypto(realm, &window)?;
    let performance_for_now = Arc::clone(&performance_clock);
    performance.set_method(
        "now",
        Arc::new(move |_| Ok(Value::Number(performance_for_now.now()))),
    );
    performance.set_read_only(
        "timeOrigin",
        Value::Number(performance_clock.time_origin_timestamp_ms),
    );
    window.set_read_only("performance", Value::Object(performance.clone()));
    // CSSOM View exposes scrollX as a readonly number. The renderer does not
    // yet have document horizontal scrolling, so the initial offset is zero.
    window.set_read_only("scrollX", Value::Number(0.0));
    // CSSOM View exposes scrollY and pageYOffset as readonly numbers. The
    // browser shell updates these host properties as the viewport scrolls.
    window.set_read_only("scrollY", Value::Number(0.0));
    window.set_read_only("pageYOffset", Value::Number(0.0));
    // The desktop shell supplies the output device scale; non-windowed
    // callers use the specification's fallback value of 1.0.
    window.set_replaceable_read_only("devicePixelRatio", Value::Number(device_pixel_ratio));
    // CSSOM View: innerWidth is the viewport width in CSS pixels, or zero
    // when the Window has no associated viewport. It is replaceable.
    let inner_width = Value::Number(viewport.map_or(0, |size| size.width) as f64);
    window.set("innerWidth", inner_width.clone());
    // CSSOM View: innerHeight is the viewport height in CSS pixels, including
    // any rendered scrollbar, or zero when the Window has no viewport. It is
    // replaceable.
    let inner_height = Value::Number(viewport.map_or(0, |size| size.height) as f64);
    window.set("innerHeight", inner_height.clone());
    window.set("onmessage", Value::Null);
    window.set("onerror", Value::Null);
    // The `onload` event handler is backed by one stable listener on the
    // Window's EventTarget, so it runs in registration order alongside
    // `addEventListener("load", ...)` listeners.
    let onload_listener = {
        let window = window.clone();
        let load_state = Arc::clone(&load_state);
        let evaluator = evaluator.clone();
        Function::from_host(
            "onload",
            Arc::new(move |arguments| {
                let handler = load_state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .onload
                    .clone();
                match handler {
                    Some(handler) => evaluator.call_with_this_reentrant(
                        &handler,
                        Value::Object(window.clone()),
                        arguments,
                    ),
                    None => Ok(Value::Undefined),
                }
            }),
        )
    };
    let load_state_for_get = Arc::clone(&load_state);
    let load_state_for_set = Arc::clone(&load_state);
    let onload_event_target = event_target.clone();
    window.define_accessor(
        "onload",
        Arc::new(move || {
            let state = load_state_for_get
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            Ok(state.onload.clone().map_or(Value::Null, Value::Function))
        }),
        Some(Arc::new(move |value| {
            let handler = match value {
                Value::Null | Value::Undefined => None,
                Value::Function(handler) => Some(handler),
                _ => return Err(type_error("window.onload must be a function or null")),
            };
            let had_handler = {
                let mut state = load_state_for_set
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let had_handler = state.onload.is_some();
                state.onload = handler.clone();
                had_handler
            };
            let listener_arguments = [
                Value::String("load".into()),
                Value::Function(onload_listener.clone()),
            ];
            match (had_handler, handler.is_some()) {
                (false, true) => {
                    add_event_listener_to_target(
                        &onload_event_target,
                        &listener_arguments,
                        "window",
                    )?;
                }
                (true, false) => {
                    remove_event_listener_from_target(&onload_event_target, &listener_arguments)?;
                }
                _ => {}
            }
            Ok(())
        })),
    );
    // HTML's `beforeunload` event handler attribute uses one stable listener
    // so it participates in Window EventTarget ordering.
    let onbeforeunload_listener = {
        let window = window.clone();
        let beforeunload_state = Arc::clone(&beforeunload_state);
        let evaluator = evaluator.clone();
        Function::from_host(
            "onbeforeunload",
            Arc::new(move |arguments| {
                let handler = beforeunload_state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .handler
                    .clone();
                let Some(handler) = handler else {
                    return Ok(Value::Undefined);
                };
                let result = evaluator.call_with_this_reentrant(
                    &handler,
                    Value::Object(window.clone()),
                    arguments,
                )?;
                if let Some(Value::Object(event)) = arguments.first()
                    && !matches!(result, Value::Null | Value::Undefined)
                {
                    if let Some(Value::Function(prevent_default)) = event.get("preventDefault") {
                        prevent_default.call(&[])?;
                    }
                    if matches!(event.get("returnValue"), Some(Value::String(value)) if value.is_empty())
                    {
                        event.set("returnValue", Value::String(result.to_string()));
                    }
                }
                Ok(Value::Undefined)
            }),
        )
    };
    let beforeunload_state_for_get = Arc::clone(&beforeunload_state);
    let beforeunload_state_for_set = Arc::clone(&beforeunload_state);
    let onbeforeunload_event_target = event_target.clone();
    window.define_accessor(
        "onbeforeunload",
        Arc::new(move || {
            let state = beforeunload_state_for_get
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            Ok(state.handler.clone().map_or(Value::Null, Value::Function))
        }),
        Some(Arc::new(move |value| {
            let handler = match value {
                Value::Null | Value::Undefined => None,
                Value::Function(handler) => Some(handler),
                _ => {
                    return Err(type_error(
                        "window.onbeforeunload must be a function or null",
                    ));
                }
            };
            let had_handler = {
                let mut state = beforeunload_state_for_set
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let had_handler = state.handler.is_some();
                state.handler = handler.clone();
                had_handler
            };
            let listener_arguments = [
                Value::String("beforeunload".into()),
                Value::Function(onbeforeunload_listener.clone()),
            ];
            match (had_handler, handler.is_some()) {
                (false, true) => {
                    add_event_listener_to_target(
                        &onbeforeunload_event_target,
                        &listener_arguments,
                        "window",
                    )?;
                }
                (true, false) => {
                    remove_event_listener_from_target(
                        &onbeforeunload_event_target,
                        &listener_arguments,
                    )?;
                }
                _ => {}
            }
            Ok(())
        })),
    );

    // The `onunload` event handler is backed by one stable listener on the
    // Window's EventTarget, so it runs in registration order alongside
    // `addEventListener("unload", ...)` listeners.
    let onunload_listener = {
        let window = window.clone();
        let unload_state = Arc::clone(&unload_state);
        let evaluator = evaluator.clone();
        Function::from_host(
            "onunload",
            Arc::new(move |arguments| {
                let handler = unload_state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .onunload
                    .clone();
                match handler {
                    Some(handler) => evaluator.call_with_this_reentrant(
                        &handler,
                        Value::Object(window.clone()),
                        arguments,
                    ),
                    None => Ok(Value::Undefined),
                }
            }),
        )
    };
    let unload_state_for_get = Arc::clone(&unload_state);
    let unload_state_for_set = Arc::clone(&unload_state);
    let onunload_event_target = event_target.clone();
    window.define_accessor(
        "onunload",
        Arc::new(move || {
            let state = unload_state_for_get
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            Ok(state.onunload.clone().map_or(Value::Null, Value::Function))
        }),
        Some(Arc::new(move |value| {
            let handler = match value {
                Value::Null | Value::Undefined => None,
                Value::Function(handler) => Some(handler),
                _ => return Err(type_error("window.onunload must be a function or null")),
            };
            let had_handler = {
                let mut state = unload_state_for_set
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let had_handler = state.onunload.is_some();
                state.onunload = handler.clone();
                had_handler
            };
            let listener_arguments = [
                Value::String("unload".into()),
                Value::Function(onunload_listener.clone()),
            ];
            match (had_handler, handler.is_some()) {
                (false, true) => {
                    add_event_listener_to_target(
                        &onunload_event_target,
                        &listener_arguments,
                        "window",
                    )?;
                }
                (true, false) => {
                    remove_event_listener_from_target(&onunload_event_target, &listener_arguments)?;
                }
                _ => {}
            }
            Ok(())
        })),
    );
    // `window.onpopstate` is an event handler IDL attribute. Keep its handler
    // in private state and expose one stable event listener so it participates
    // in Window listener ordering.
    let popstate_state = Arc::new(Mutex::new(WindowPopstateState::default()));
    let onpopstate_listener = {
        let window = window.clone();
        let popstate_state = Arc::clone(&popstate_state);
        let evaluator = evaluator.clone();
        Function::from_host(
            "onpopstate",
            Arc::new(move |arguments| {
                let handler = popstate_state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .handler
                    .clone();
                match handler {
                    Some(handler) => evaluator.call_with_this_reentrant(
                        &handler,
                        Value::Object(window.clone()),
                        arguments,
                    ),
                    None => Ok(Value::Undefined),
                }
            }),
        )
    };
    let popstate_state_for_get = Arc::clone(&popstate_state);
    let popstate_state_for_set = Arc::clone(&popstate_state);
    let onpopstate_event_target = event_target.clone();
    window.define_accessor(
        "onpopstate",
        Arc::new(move || {
            let state = popstate_state_for_get
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            Ok(state.handler.clone().map_or(Value::Null, Value::Function))
        }),
        Some(Arc::new(move |value| {
            let handler = match value {
                Value::Null | Value::Undefined => None,
                Value::Function(handler) => Some(handler),
                _ => return Err(type_error("window.onpopstate must be a function or null")),
            };
            let had_handler = {
                let mut state = popstate_state_for_set
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let had_handler = state.handler.is_some();
                state.handler = handler.clone();
                had_handler
            };
            let listener_arguments = [
                Value::String("popstate".into()),
                Value::Function(onpopstate_listener.clone()),
            ];
            match (had_handler, handler.is_some()) {
                (false, true) => {
                    add_event_listener_to_target(
                        &onpopstate_event_target,
                        &listener_arguments,
                        "window",
                    )?;
                }
                (true, false) => {
                    remove_event_listener_from_target(
                        &onpopstate_event_target,
                        &listener_arguments,
                    )?;
                }
                _ => {}
            }
            Ok(())
        })),
    );
    // `window.onhashchange` is an event handler IDL attribute. Keep its
    // handler in private state and expose one stable event listener so it
    // participates in Window listener ordering.
    let hashchange_state = Arc::new(Mutex::new(WindowHashchangeState::default()));
    let onhashchange_listener = {
        let window = window.clone();
        let hashchange_state = Arc::clone(&hashchange_state);
        let evaluator = evaluator.clone();
        Function::from_host(
            "onhashchange",
            Arc::new(move |arguments| {
                let handler = hashchange_state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .handler
                    .clone();
                match handler {
                    Some(handler) => evaluator.call_with_this_reentrant(
                        &handler,
                        Value::Object(window.clone()),
                        arguments,
                    ),
                    None => Ok(Value::Undefined),
                }
            }),
        )
    };
    let hashchange_state_for_get = Arc::clone(&hashchange_state);
    let hashchange_state_for_set = Arc::clone(&hashchange_state);
    let onhashchange_event_target = event_target.clone();
    window.define_accessor(
        "onhashchange",
        Arc::new(move || {
            let state = hashchange_state_for_get
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            Ok(state.handler.clone().map_or(Value::Null, Value::Function))
        }),
        Some(Arc::new(move |value| {
            let handler = match value {
                Value::Null | Value::Undefined => None,
                Value::Function(handler) => Some(handler),
                _ => return Err(type_error("window.onhashchange must be a function or null")),
            };
            let had_handler = {
                let mut state = hashchange_state_for_set
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let had_handler = state.handler.is_some();
                state.handler = handler.clone();
                had_handler
            };
            let listener_arguments = [
                Value::String("hashchange".into()),
                Value::Function(onhashchange_listener.clone()),
            ];
            match (had_handler, handler.is_some()) {
                (false, true) => {
                    add_event_listener_to_target(
                        &onhashchange_event_target,
                        &listener_arguments,
                        "window",
                    )?;
                }
                (true, false) => {
                    remove_event_listener_from_target(
                        &onhashchange_event_target,
                        &listener_arguments,
                    )?;
                }
                _ => {}
            }
            Ok(())
        })),
    );
    // `window.onkeydown` is an event handler IDL attribute. Keep its handler
    // in private state and expose one stable listener on Window.
    let keydown_state = Arc::new(Mutex::new(WindowKeydownState::default()));
    let onkeydown_listener = {
        let window = window.clone();
        let keydown_state = Arc::clone(&keydown_state);
        let evaluator = evaluator.clone();
        Function::from_host(
            "onkeydown",
            Arc::new(move |arguments| {
                let handler = keydown_state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .handler
                    .clone();
                if let Some(handler) = handler {
                    let result = evaluator.call_with_this_reentrant(
                        &handler,
                        Value::Object(window.clone()),
                        arguments,
                    )?;
                    if matches!(result, Value::Boolean(false))
                        && let Some(Value::Object(event)) = arguments.first()
                        && let Some(Value::Function(prevent_default)) = event.get("preventDefault")
                    {
                        prevent_default.call(&[])?;
                    }
                }
                Ok(Value::Undefined)
            }),
        )
    };
    let keydown_state_for_get = Arc::clone(&keydown_state);
    let keydown_state_for_set = Arc::clone(&keydown_state);
    let onkeydown_event_target = event_target.clone();
    window.define_accessor(
        "onkeydown",
        Arc::new(move || {
            let state = keydown_state_for_get
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            Ok(state.handler.clone().map_or(Value::Null, Value::Function))
        }),
        Some(Arc::new(move |value| {
            let handler = match value {
                Value::Null | Value::Undefined => None,
                Value::Function(handler) => Some(handler),
                _ => return Err(type_error("window.onkeydown must be a function or null")),
            };
            let had_handler = {
                let mut state = keydown_state_for_set
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let had_handler = state.handler.is_some();
                state.handler = handler.clone();
                had_handler
            };
            let listener_arguments = [
                Value::String("keydown".into()),
                Value::Function(onkeydown_listener.clone()),
            ];
            match (had_handler, handler.is_some()) {
                (false, true) => {
                    add_event_listener_to_target(
                        &onkeydown_event_target,
                        &listener_arguments,
                        "window",
                    )?;
                }
                (true, false) => {
                    remove_event_listener_from_target(
                        &onkeydown_event_target,
                        &listener_arguments,
                    )?;
                }
                _ => {}
            }
            Ok(())
        })),
    );

    // `window.onkeyup` is an event handler IDL attribute. Keep its handler
    // in private state and expose one stable listener on Window.
    let keyup_state = Arc::new(Mutex::new(WindowKeyupState::default()));
    let onkeyup_listener = {
        let window = window.clone();
        let keyup_state = Arc::clone(&keyup_state);
        let evaluator = evaluator.clone();
        Function::from_host(
            "onkeyup",
            Arc::new(move |arguments| {
                let handler = keyup_state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .handler
                    .clone();
                if let Some(handler) = handler {
                    let result = evaluator.call_with_this_reentrant(
                        &handler,
                        Value::Object(window.clone()),
                        arguments,
                    )?;
                    if matches!(result, Value::Boolean(false))
                        && let Some(Value::Object(event)) = arguments.first()
                        && let Some(Value::Function(prevent_default)) = event.get("preventDefault")
                    {
                        prevent_default.call(&[])?;
                    }
                }
                Ok(Value::Undefined)
            }),
        )
    };
    let keyup_state_for_get = Arc::clone(&keyup_state);
    let keyup_state_for_set = Arc::clone(&keyup_state);
    let onkeyup_event_target = event_target.clone();
    window.define_accessor(
        "onkeyup",
        Arc::new(move || {
            let state = keyup_state_for_get
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            Ok(state.handler.clone().map_or(Value::Null, Value::Function))
        }),
        Some(Arc::new(move |value| {
            let handler = match value {
                Value::Null | Value::Undefined => None,
                Value::Function(handler) => Some(handler),
                _ => return Err(type_error("window.onkeyup must be a function or null")),
            };
            let had_handler = {
                let mut state = keyup_state_for_set
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let had_handler = state.handler.is_some();
                state.handler = handler.clone();
                had_handler
            };
            let listener_arguments = [
                Value::String("keyup".into()),
                Value::Function(onkeyup_listener.clone()),
            ];
            match (had_handler, handler.is_some()) {
                (false, true) => {
                    add_event_listener_to_target(
                        &onkeyup_event_target,
                        &listener_arguments,
                        "window",
                    )?;
                }
                (true, false) => {
                    remove_event_listener_from_target(&onkeyup_event_target, &listener_arguments)?;
                }
                _ => {}
            }
            Ok(())
        })),
    );

    // CSSOM View's `window.onscroll` is an event handler IDL attribute. Keep
    // one stable listener so it participates in registration order with
    // `addEventListener("scroll", ...)` listeners.
    let onscroll_listener = {
        let window = window.clone();
        let scroll_state = Arc::clone(&scroll_state);
        let evaluator = evaluator.clone();
        Function::from_host(
            "onscroll",
            Arc::new(move |arguments| {
                let handler = scroll_state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .handler
                    .clone();
                match handler {
                    Some(handler) => evaluator.call_with_this_reentrant(
                        &handler,
                        Value::Object(window.clone()),
                        arguments,
                    ),
                    None => Ok(Value::Undefined),
                }
            }),
        )
    };
    let scroll_state_for_get = Arc::clone(&scroll_state);
    let scroll_state_for_set = Arc::clone(&scroll_state);
    let onscroll_event_target = event_target.clone();
    window.define_accessor(
        "onscroll",
        Arc::new(move || {
            let state = scroll_state_for_get
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            Ok(state.handler.clone().map_or(Value::Null, Value::Function))
        }),
        Some(Arc::new(move |value| {
            let handler = match value {
                Value::Null | Value::Undefined => None,
                Value::Function(handler) => Some(handler),
                _ => return Err(type_error("window.onscroll must be a function or null")),
            };
            let had_handler = {
                let mut state = scroll_state_for_set
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let had_handler = state.handler.is_some();
                state.handler = handler.clone();
                had_handler
            };
            let listener_arguments = [
                Value::String("scroll".into()),
                Value::Function(onscroll_listener.clone()),
            ];
            match (had_handler, handler.is_some()) {
                (false, true) => {
                    add_event_listener_to_target(
                        &onscroll_event_target,
                        &listener_arguments,
                        "window",
                    )?;
                }
                (true, false) => {
                    remove_event_listener_from_target(&onscroll_event_target, &listener_arguments)?;
                }
                _ => {}
            }
            Ok(())
        })),
    );

    // `window.onresize` is an event handler IDL attribute. Keep its handler
    // in private state and expose one stable event listener so it participates
    // in Window listener ordering.
    let resize_state_for_get = Arc::clone(&resize_state);
    let resize_state_for_set = Arc::clone(&resize_state);
    let resize_window = window.clone();
    let resize_evaluator = evaluator.clone();
    let onresize_listener = Function::from_host(
        "onresize",
        Arc::new(move |arguments| {
            let handler = resize_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .handler
                .clone();
            match handler {
                Some(handler) => resize_evaluator.call_with_this_reentrant(
                    &handler,
                    Value::Object(resize_window.clone()),
                    arguments,
                ),
                None => Ok(Value::Undefined),
            }
        }),
    );
    let onresize_event_target = event_target.clone();
    window.define_accessor(
        "onresize",
        Arc::new(move || {
            let state = resize_state_for_get
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            Ok(state.handler.clone().map_or(Value::Null, Value::Function))
        }),
        Some(Arc::new(move |value| {
            let handler = match value {
                Value::Null | Value::Undefined => None,
                Value::Function(handler) => Some(handler),
                _ => return Err(type_error("window.onresize must be a function or null")),
            };
            let had_handler = {
                let mut state = resize_state_for_set
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let had_handler = state.handler.is_some();
                state.handler = handler.clone();
                had_handler
            };
            let listener_arguments = [
                Value::String("resize".into()),
                Value::Function(onresize_listener.clone()),
            ];
            match (had_handler, handler.is_some()) {
                (false, true) => {
                    add_event_listener_to_target(
                        &onresize_event_target,
                        &listener_arguments,
                        "window",
                    )?;
                }
                (true, false) => {
                    remove_event_listener_from_target(&onresize_event_target, &listener_arguments)?;
                }
                _ => {}
            }
            Ok(())
        })),
    );
    // `window.onclick` is an event handler IDL attribute. Keep its handler
    // in private state and expose one stable bubble-phase listener so it
    // participates in Window listener ordering.
    let onclick_listener = {
        let window = window.clone();
        let click_state = Arc::clone(&click_state);
        let evaluator = evaluator.clone();
        Function::from_host(
            "onclick",
            Arc::new(move |arguments| {
                let handler = click_state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .handler
                    .clone();
                match handler {
                    Some(handler) => evaluator.call_with_this_reentrant(
                        &handler,
                        Value::Object(window.clone()),
                        arguments,
                    ),
                    None => Ok(Value::Undefined),
                }
            }),
        )
    };
    let click_state_for_get = Arc::clone(&click_state);
    let click_state_for_set = Arc::clone(&click_state);
    let onclick_event_target = event_target.clone();
    window.define_accessor(
        "onclick",
        Arc::new(move || {
            let state = click_state_for_get
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            Ok(state.handler.clone().map_or(Value::Null, Value::Function))
        }),
        Some(Arc::new(move |value| {
            let handler = match value {
                Value::Null | Value::Undefined => None,
                Value::Function(handler) => Some(handler),
                _ => return Err(type_error("window.onclick must be a function or null")),
            };
            let had_handler = {
                let mut state = click_state_for_set
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let had_handler = state.handler.is_some();
                state.handler = handler.clone();
                had_handler
            };
            let listener_arguments = [
                Value::String("click".into()),
                Value::Function(onclick_listener.clone()),
            ];
            match (had_handler, handler.is_some()) {
                (false, true) => {
                    add_event_listener_to_target(
                        &onclick_event_target,
                        &listener_arguments,
                        "window",
                    )?;
                }
                (true, false) => {
                    remove_event_listener_from_target(&onclick_event_target, &listener_arguments)?;
                }
                _ => {}
            }
            Ok(())
        })),
    );
    history.set("scrollRestoration", Value::String("auto".into()));
    window.set("__mediaQueryLists", Value::Object(Object::new()));
    let load_window = window.clone();
    let load_state_for_dispatch = Arc::clone(&load_state);
    let load_dispatch_event_target = event_target.clone();
    window.set_method(
        "__dispatchLoad",
        Arc::new(move |_| {
            dispatch_load_event(
                &load_window,
                &load_dispatch_event_target,
                &load_state_for_dispatch,
            )?;
            Ok(Value::Undefined)
        }),
    );

    let beforeunload_window = window.clone();
    let beforeunload_event_target = event_target.clone();
    window.set_method(
        "__dispatchBeforeunload",
        Arc::new(move |_| {
            dispatch_beforeunload_event(&beforeunload_window, &beforeunload_event_target)
                .map(Value::Boolean)
        }),
    );

    let unload_window = window.clone();
    let unload_state_for_dispatch = Arc::clone(&unload_state);
    let unload_dispatch_event_target = event_target.clone();
    window.set_method(
        "__dispatchUnload",
        Arc::new(move |_| {
            dispatch_unload_event(
                &unload_window,
                &unload_dispatch_event_target,
                &unload_state_for_dispatch,
            )?;
            Ok(Value::Undefined)
        }),
    );

    let resize_window = window.clone();
    let resize_event_target = event_target.clone();
    window.set_method(
        "__dispatchResize",
        Arc::new(move |_| {
            let event = event_object("resize".into(), false, false);
            dispatch_event_target(
                &resize_event_target,
                &resize_window,
                &[Value::Object(event)],
            )?;
            Ok(Value::Undefined)
        }),
    );

    let window_origin = Url::parse(initial_url)
        .map(|url| url.origin().ascii_serialization())
        .unwrap_or_else(|_| "null".into());
    window.set("__postMessageOrigin", Value::String(window_origin));

    let messages_for_post_message = Arc::clone(&messages);
    let post_message_window = window.clone();
    window.set_method(
        "postMessage",
        Arc::new(move |arguments| {
            let target = message_target_origin(arguments)?;
            let origin = message_origin(&post_message_window);
            if target != "*" && target != "/" && target != origin {
                return Ok(Value::Undefined);
            }
            let data = structured_clone(
                arguments.first().unwrap_or(&Value::Undefined),
                arguments.get(1),
            )?;
            messages_for_post_message
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .messages
                .push_back(data);
            Ok(Value::Undefined)
        }),
    );

    let media_window = window.clone();
    window.set_method(
        "matchMedia",
        Arc::new(move |arguments| {
            let query = arguments.first().map_or_else(String::new, Value::to_string);
            let current_viewport = match (
                media_window.get("innerWidth"),
                media_window.get("innerHeight"),
            ) {
                (Some(Value::Number(width)), Some(Value::Number(height))) => Some(ViewportSize {
                    width: width.max(0.0) as u32,
                    height: height.max(0.0) as u32,
                }),
                _ => None,
            };
            let current_ratio = match media_window.get("devicePixelRatio") {
                Some(Value::Number(ratio)) => ratio,
                _ => 1.0,
            };
            let list = media_query_list(&query, media_state(current_viewport, current_ratio));
            let listeners = list
                .get("__listeners")
                .expect("MediaQueryList listeners should be installed");
            list.set_method(
                "addEventListener",
                Arc::new({
                    let list = list.clone();
                    move |arguments| {
                        let [Value::String(event_type), callback, ..] = arguments else {
                            return Ok(Value::Undefined);
                        };
                        if event_type == "change"
                            && matches!(callback, Value::Function(_) | Value::Object(_))
                        {
                            let listeners = list
                                .get("__listeners")
                                .and_then(|value| match value {
                                    Value::Object(value) => Some(value),
                                    _ => None,
                                })
                                .expect("MediaQueryList listeners should be installed");
                            if !(0..listeners.len()).any(|index| {
                                listeners
                                    .get(&index.to_string())
                                    .is_some_and(|value| value == *callback)
                            }) {
                                listeners.set(listeners.len().to_string(), callback.clone());
                            }
                        }
                        Ok(Value::Undefined)
                    }
                }),
            );
            let list_for_remove = list.clone();
            list.set_method(
                "removeEventListener",
                Arc::new(move |arguments| {
                    let [Value::String(event_type), callback, ..] = arguments else {
                        return Ok(Value::Undefined);
                    };
                    if event_type == "change"
                        && let Some(Value::Object(listeners)) = list_for_remove.get("__listeners")
                    {
                        for index in 0..listeners.len() {
                            if listeners
                                .get(&index.to_string())
                                .is_some_and(|value| value == *callback)
                            {
                                listeners.set(index.to_string(), Value::Undefined);
                            }
                        }
                    }
                    Ok(Value::Undefined)
                }),
            );
            let list_for_add = list.clone();
            list.set_method(
                "addListener",
                Arc::new(move |arguments| {
                    if let Some(callback) = arguments.first()
                        && let Some(Value::Function(add)) = list_for_add.get("addEventListener")
                    {
                        add.call(&[Value::String("change".into()), callback.clone()])?;
                    }
                    Ok(Value::Undefined)
                }),
            );
            let list_for_remove_listener = list.clone();
            list.set_method(
                "removeListener",
                Arc::new(move |arguments| {
                    if let Some(callback) = arguments.first()
                        && let Some(Value::Function(remove)) =
                            list_for_remove_listener.get("removeEventListener")
                    {
                        remove.call(&[Value::String("change".into()), callback.clone()])?;
                    }
                    Ok(Value::Undefined)
                }),
            );
            if let Value::Object(lists) =
                media_window.get("__mediaQueryLists").expect("media lists")
            {
                lists.set(lists.len().to_string(), Value::Object(list.clone()));
            }
            drop(listeners);
            Ok(Value::Object(list))
        }),
    );
    let update_media_window = window.clone();
    let evaluator_for_media = evaluator.clone();
    window.set_method(
        "__updateMediaQueries",
        Arc::new(move |arguments| {
            let width = arguments.first().and_then(|value| match value {
                Value::Number(value) => Some(*value as u32),
                _ => None,
            });
            let height = arguments.get(1).and_then(|value| match value {
                Value::Number(value) => Some(*value as u32),
                _ => None,
            });
            let ratio = arguments
                .get(2)
                .and_then(|value| match value {
                    Value::Number(value) => Some(*value),
                    _ => None,
                })
                .unwrap_or(1.0);
            update_media_query_lists(
                &update_media_window,
                media_state(
                    width
                        .zip(height)
                        .map(|(width, height)| ViewportSize { width, height }),
                    ratio,
                ),
                &evaluator_for_media,
            );
            Ok(Value::Undefined)
        }),
    );

    let timers_for_timeout = Arc::clone(&timers);
    let nesting_for_timeout = Arc::clone(&nesting_context);
    window.set_method(
        "setTimeout",
        Arc::new(move |arguments| {
            let handler = match arguments.first() {
                Some(Value::Function(function)) => TimerHandler::Callback(function.clone()),
                Some(_) if !allow_string_compilation => {
                    return Err(JsError::runtime(
                        "string timer compilation denied by document policy",
                    ));
                }
                Some(value) => TimerHandler::Source(value.to_string()),
                None => return Err(JsError::runtime("setTimeout() requires a handler")),
            };
            let nesting = nesting_for_timeout.load(Ordering::Acquire);
            let requested_delay = timer_delay(arguments.get(1))?;
            let delay = if nesting > 5 && requested_delay < 4 {
                4
            } else {
                requested_delay
            };
            let callback_arguments = arguments.get(2..).unwrap_or_default().to_vec();
            let id = timers_for_timeout
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .set_timeout(handler, delay, callback_arguments, nesting + 1);
            Ok(Value::Number(f64::from(id.0)))
        }),
    );
    if let Some(timeout) = window.get("setTimeout") {
        realm.register_global_value("setTimeout", timeout)?;
    }

    let microtasks_for_queue = Arc::clone(&microtasks);
    window.set_method(
        "queueMicrotask",
        Arc::new(move |arguments| {
            let Some(Value::Function(function)) = arguments.first() else {
                return Err(JsError::runtime(
                    "queueMicrotask() requires a function callback",
                ));
            };
            microtasks_for_queue
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .enqueue(function.clone());
            Ok(Value::Undefined)
        }),
    );

    let timers_for_interval = Arc::clone(&timers);
    window.set_method(
        "setInterval",
        Arc::new(move |arguments| {
            let Some(Value::Function(function)) = arguments.first() else {
                return Err(JsError::runtime(
                    "setInterval() requires a function callback",
                ));
            };
            let delay = timer_delay(arguments.get(1))?;
            let callback_arguments = arguments.iter().skip(2).cloned().collect();
            let mut timers = timers_for_interval
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            Ok(Value::Number(
                timers
                    .set_interval(function.clone(), delay, callback_arguments)
                    .0 as f64,
            ))
        }),
    );

    let timers_for_clear = Arc::clone(&timers);
    let clear_interval: js::HostFunction = Arc::new(move |arguments: &[Value]| {
        if let Some(id) = timer_id(arguments.first()) {
            timers_for_clear
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clear_interval(id);
        }
        Ok(Value::Undefined)
    });
    window.set_method("clearInterval", Arc::clone(&clear_interval));
    window.set_method("clearTimeout", clear_interval);

    let animation_frames_for_request = Arc::clone(&animation_frames);
    window.set_method(
        "requestAnimationFrame",
        Arc::new(move |arguments| {
            let Some(Value::Function(function)) = arguments.first() else {
                return Err(JsError::runtime(
                    "requestAnimationFrame() requires a function callback",
                ));
            };
            let id = animation_frames_for_request
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .request(function.clone());
            Ok(Value::Number(id as f64))
        }),
    );

    let animation_frames_for_cancel = Arc::clone(&animation_frames);
    window.set_method(
        "cancelAnimationFrame",
        Arc::new(move |arguments| {
            if let Some(Value::Number(id)) = arguments.first()
                && id.is_finite()
                && *id >= 0.0
            {
                animation_frames_for_cancel
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .cancel(id.trunc().min(u32::MAX as f64) as u32);
            }
            Ok(Value::Undefined)
        }),
    );

    let animation_frames_for_pump = Arc::clone(&animation_frames);
    let microtasks_for_animation = Arc::clone(&microtasks);
    let evaluator_for_animation = evaluator.clone();
    window.set_method(
        "__runAnimationFrames",
        Arc::new(move |_| {
            let (timestamp, handles) = animation_frames_for_pump
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take_for_frame(Instant::now());
            let mut fired = 0;
            for handle in handles {
                let callback = animation_frames_for_pump
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take_callback(handle);
                let Some(callback) = callback else {
                    continue;
                };
                if let Err(error) = evaluator_for_animation.call_with_this_reentrant(
                    &callback,
                    Value::Undefined,
                    &[Value::Number(timestamp)],
                ) {
                    log::warn!("requestAnimationFrame callback threw: {error}");
                }
                fired += 1;
                drain_microtasks(&microtasks_for_animation, &evaluator_for_animation);
            }
            Ok(Value::Number(fired as f64))
        }),
    );

    // Event-loop queries: how long until the next timer is due (in
    // milliseconds, or -1 when none is pending) and whether any animation
    // frame callback is waiting for the next frame.
    let timers_for_deadline = Arc::clone(&timers);
    window.set_method(
        "__nextTimerDelay",
        Arc::new(move |_| {
            let due = timers_for_deadline
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .queue
                .next_due();
            Ok(Value::Number(due.map_or(-1.0, |due| {
                due.saturating_duration_since(Instant::now()).as_secs_f64() * 1000.0
            })))
        }),
    );
    let animation_frames_for_query = Arc::clone(&animation_frames);
    window.set_method(
        "__hasAnimationFrames",
        Arc::new(move |_| {
            Ok(Value::Boolean(
                !animation_frames_for_query
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .callbacks
                    .is_empty(),
            ))
        }),
    );

    let timers_for_pump = Arc::clone(&timers);
    let microtasks_for_timer = Arc::clone(&microtasks);
    let evaluator_for_timers = evaluator.clone();
    window.set_method(
        "__runTimers",
        Arc::new(move |_| {
            let mut fired = 0;
            let mut delivered = HashSet::new();
            loop {
                let callback = timers_for_pump
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take_due(Instant::now());
                let Some((id, callback)) = callback else {
                    break;
                };
                if !delivered.insert(id) {
                    break;
                }
                let previous_nesting =
                    nesting_context.swap(callback.nesting_level, Ordering::AcqRel);
                let result = match callback.handler {
                    TimerHandler::Callback(function) => evaluator_for_timers.call_with_this(
                        &function,
                        timer_this.clone(),
                        &callback.arguments,
                    ),
                    TimerHandler::Source(_) if !allow_string_compilation => Err(JsError::runtime(
                        "string timer compilation denied by document policy",
                    )),
                    TimerHandler::Source(source) => {
                        evaluator_for_timers.evaluate_script_with_this(&source, timer_this.clone())
                    }
                };
                nesting_context.store(previous_nesting, Ordering::Release);
                if let Err(error) = result {
                    log::warn!("window timer callback threw: {error}");
                }
                fired += 1;
                drain_microtasks(&microtasks_for_timer, &evaluator_for_timers);
            }
            Ok(Value::Number(fired as f64))
        }),
    );

    let microtasks_for_pump = Arc::clone(&microtasks);
    let evaluator_for_microtasks = evaluator.clone();
    window.set_method(
        "__runMicrotasks",
        Arc::new(move |_| {
            let completed = drain_microtasks(&microtasks_for_pump, &evaluator_for_microtasks);
            Ok(Value::Number(completed as f64))
        }),
    );

    let window_event_target = event_target.clone();
    window.set_method(
        "addEventListener",
        Arc::new(move |arguments| {
            add_event_listener_to_target(&window_event_target, arguments, "window")
        }),
    );

    let window_event_target = event_target.clone();
    window.set_method(
        "removeEventListener",
        Arc::new(move |arguments| {
            remove_event_listener_from_target(&window_event_target, arguments)
        }),
    );

    let dispatch_window_event_target = event_target.clone();
    let dispatch_window = window.clone();
    window.set_method(
        "dispatchEvent",
        Arc::new(move |arguments| {
            dispatch_event_target(&dispatch_window_event_target, &dispatch_window, arguments)
        }),
    );
    let create_keydown_event = window.clone();
    window.set_method(
        "__createKeydownEvent",
        Arc::new(move |arguments| {
            let string = |index: usize| {
                arguments.get(index).and_then(|value| match value {
                    Value::String(value) => Some(value.as_str()),
                    _ => None,
                })
            };
            let number = |index: usize| {
                arguments.get(index).and_then(|value| match value {
                    Value::Number(value) => Some(*value as u32),
                    _ => None,
                })
            };
            let boolean = |index: usize| {
                arguments
                    .get(index)
                    .is_some_and(|value| matches!(value, Value::Boolean(true)))
            };
            let event = keyboard_event(
                "keydown",
                string(0).unwrap_or_default(),
                string(1).unwrap_or_default(),
                number(2).unwrap_or(0),
                boolean(3),
                boolean(4),
                boolean(5),
                boolean(6),
                boolean(7),
            );
            Ok(Value::Object(event))
        }),
    );
    let create_keyup_event = window.clone();
    window.set_method(
        "__createKeyupEvent",
        Arc::new(move |arguments| {
            let string = |index: usize| {
                arguments.get(index).and_then(|value| match value {
                    Value::String(value) => Some(value.as_str()),
                    _ => None,
                })
            };
            let number = |index: usize| {
                arguments.get(index).and_then(|value| match value {
                    Value::Number(value) => Some(*value as u32),
                    _ => None,
                })
            };
            let boolean = |index: usize| {
                arguments
                    .get(index)
                    .is_some_and(|value| matches!(value, Value::Boolean(true)))
            };
            let event = keyboard_event(
                "keyup",
                string(0).unwrap_or_default(),
                string(1).unwrap_or_default(),
                number(2).unwrap_or(0),
                boolean(3),
                boolean(4),
                boolean(5),
                boolean(6),
                boolean(7),
            );
            Ok(Value::Object(event))
        }),
    );
    let dispatch_keydown_event_target = event_target.clone();
    let dispatch_keydown_window = window.clone();
    window.set_method(
        "__dispatchKeydownAtWindow",
        Arc::new(move |arguments| {
            dispatch_event_target_preserving_target(
                &dispatch_keydown_event_target,
                &dispatch_keydown_window,
                arguments,
            )
        }),
    );
    let dispatch_keyup_event_target = event_target.clone();
    let dispatch_keyup_window = window.clone();
    window.set_method(
        "__dispatchKeyupAtWindow",
        Arc::new(move |arguments| {
            dispatch_event_target_preserving_target(
                &dispatch_keyup_event_target,
                &dispatch_keyup_window,
                arguments,
            )
        }),
    );
    let dispatch_keydown_creator = create_keydown_event.clone();
    let dispatch_keydown_event_target = event_target.clone();
    let dispatch_keydown_window = window.clone();
    window.set_method(
        "__dispatchKeydown",
        Arc::new(move |arguments| {
            let Some(Value::Function(create)) =
                dispatch_keydown_creator.get("__createKeydownEvent")
            else {
                return Err(JsError::runtime(
                    "window keydown event constructor is not installed",
                ));
            };
            let event = create.call(arguments)?;
            dispatch_event_target(
                &dispatch_keydown_event_target,
                &dispatch_keydown_window,
                &[event],
            )
        }),
    );
    let dispatch_keyup_creator = create_keyup_event.clone();
    let dispatch_keyup_event_target = event_target.clone();
    let dispatch_keyup_window = window.clone();
    window.set_method(
        "__dispatchKeyup",
        Arc::new(move |arguments| {
            let Some(Value::Function(create)) = dispatch_keyup_creator.get("__createKeyupEvent")
            else {
                return Err(JsError::runtime(
                    "window keyup event constructor is not installed",
                ));
            };
            let event = create.call(arguments)?;
            dispatch_event_target(
                &dispatch_keyup_event_target,
                &dispatch_keyup_window,
                &[event],
            )
        }),
    );
    window.set_method("HashChangeEvent", Arc::new(hashchange_event_constructor));
    window.set_method("CustomEvent", Arc::new(custom_event_constructor));
    window.set_method("KeyboardEvent", Arc::new(keyboard_event_constructor));
    realm.register_global_function("CustomEvent", Arc::new(custom_event_constructor))?;
    realm.register_global_function("KeyboardEvent", Arc::new(keyboard_event_constructor))?;

    let report_window_event_target = event_target.clone();
    let report_window = window.clone();
    window.set_method(
        "__reportError",
        Arc::new(move |arguments| {
            dispatch_event_target(&report_window_event_target, &report_window, arguments)
        }),
    );

    let scroll_window_event_target = event_target.clone();
    let scroll_window = window.clone();
    window.set_method(
        "__dispatchScroll",
        Arc::new(move |_| {
            let event = event_object("scroll".into(), false, false);
            dispatch_event_target(
                &scroll_window_event_target,
                &scroll_window,
                &[Value::Object(event)],
            )?;
            Ok(Value::Undefined)
        }),
    );

    let messages_for_pump = Arc::clone(&messages);
    let microtasks_for_message = Arc::clone(&microtasks);
    let evaluator_for_message = evaluator.clone();
    let message_window = window.clone();
    let event_target_for_message = event_target.clone();
    window.set_method(
        "__runMessages",
        Arc::new(move |_| {
            let mut delivered = 0;
            loop {
                let message = messages_for_pump
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .messages
                    .pop_front();
                let Some(message) = message else { break };
                invoke_message(
                    &message_window,
                    &event_target_for_message,
                    message,
                    message_origin(&message_window),
                );
                drain_microtasks(&microtasks_for_message, &evaluator_for_message);
                delivered += 1;
            }
            Ok(Value::Number(delivered as f64))
        }),
    );
    let hashchange_events_for_pump = Arc::clone(&hashchange_events);
    let hashchange_window = window.clone();
    let hashchange_event_target = event_target.clone();
    window.set_method(
        "__runHashchangeEvents",
        Arc::new(move |_| {
            let mut delivered = 0;
            loop {
                let event = hashchange_events_for_pump
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .events
                    .pop_front();
                let Some((old_url, new_url)) = event else {
                    break;
                };
                invoke_hashchange(
                    &hashchange_window,
                    &hashchange_event_target,
                    &old_url,
                    &new_url,
                );
                delivered += 1;
            }
            Ok(Value::Number(delivered as f64))
        }),
    );
    window.set("history", Value::Object(history.clone()));
    let location_for_window = location.clone();
    window.set_method(
        "location",
        Arc::new(move |_| Ok(Value::Object(location_for_window.clone()))),
    );
    let location_for_sync = location.clone();
    window.set_method(
        "__syncLocation",
        Arc::new(move |arguments| {
            if let Some(Value::String(href)) = arguments.first() {
                location_for_sync.set("href", Value::String(href.clone()));
            }
            Ok(Value::Undefined)
        }),
    );

    let history_for_state = Arc::clone(&session);
    history.define_accessor(
        "state",
        Arc::new(move || {
            let session = lock_history(&history_for_state);
            clone_for_storage(&session.current().state)
        }),
        None,
    );

    let history_for_same_document = history.clone();
    let location_for_same_document = location.clone();
    let window_for_same_document = window.clone();
    let session_for_same_document = Arc::clone(&session);
    let event_target_for_same_document = event_target.clone();
    let hashchange_events_for_same_document = Arc::clone(&hashchange_events);
    window.set_method(
        "__navigateSameDocument",
        Arc::new(move |arguments| {
            let Some(Value::String(serialized_url)) = arguments.first() else {
                return Err(JsError::runtime(
                    "same-document navigation requires a URL string",
                ));
            };
            let target = Url::parse(serialized_url)
                .map_err(|error| JsError::runtime(format!("invalid same-document URL: {error}")))?;
            let replace = matches!(arguments.get(1), Some(Value::Boolean(true)));
            let mut session = lock_history(&session_for_same_document);
            let current_url = session.current().url.clone();
            if current_url.origin() != target.origin()
                || current_url.path() != target.path()
                || current_url.query() != target.query()
            {
                return Err(JsError::runtime(
                    "same-document navigation must only change the fragment",
                ));
            }
            if current_url.fragment() == target.fragment() {
                return Ok(Value::Undefined);
            }
            let old_url = current_url;
            let state = session.current().state.clone();
            if replace {
                let current = session.current;
                session.entries[current] = HistoryEntry { url: target, state };
            } else {
                let current = session.current;
                session.entries.truncate(current + 1);
                session.entries.push(HistoryEntry { url: target, state });
                session.current += 1;
            }
            let new_url = session.current().url.clone();
            sync_history_properties(
                &history_for_same_document,
                &location_for_same_document,
                &window_for_same_document,
                &session,
            );
            invoke_popstate(
                &window_for_same_document,
                &event_target_for_same_document,
                &session.current().state,
            );
            if old_url.fragment() != new_url.fragment() {
                queue_hashchange(&hashchange_events_for_same_document, old_url, new_url);
            }
            Ok(Value::Undefined)
        }),
    );

    let initial_session = lock_history(&session);
    sync_history_properties(&history, &location, &window, &initial_session);
    drop(initial_session);

    let history_for_back = history.clone();
    let location_for_back = location.clone();
    let window_for_back = window.clone();
    let event_target_for_back = event_target.clone();
    let session_for_back = Arc::clone(&session);
    let hashchange_events_for_back = Arc::clone(&hashchange_events);
    history.set_method(
        "back",
        Arc::new(move |_| {
            let mut session = lock_history(&session_for_back);
            if session.current > 0 {
                let old_url = session.current().url.clone();
                session.current -= 1;
                sync_history_properties(
                    &history_for_back,
                    &location_for_back,
                    &window_for_back,
                    &session,
                );
                invoke_popstate(
                    &window_for_back,
                    &event_target_for_back,
                    &session.current().state,
                );
                if old_url.fragment() != session.current().url.fragment() {
                    queue_hashchange(
                        &hashchange_events_for_back,
                        old_url,
                        session.current().url.clone(),
                    );
                }
            }
            Ok(Value::Undefined)
        }),
    );

    let history_for_forward = history.clone();
    let location_for_forward = location.clone();
    let window_for_forward = window.clone();
    let event_target_for_forward = event_target.clone();
    let session_for_forward = Arc::clone(&session);
    let hashchange_events_for_forward = Arc::clone(&hashchange_events);
    history.set_method(
        "forward",
        Arc::new(move |_| {
            let mut session = lock_history(&session_for_forward);
            if session.current + 1 < session.entries.len() {
                let old_url = session.current().url.clone();
                session.current += 1;
                sync_history_properties(
                    &history_for_forward,
                    &location_for_forward,
                    &window_for_forward,
                    &session,
                );
                invoke_popstate(
                    &window_for_forward,
                    &event_target_for_forward,
                    &session.current().state,
                );
                if old_url.fragment() != session.current().url.fragment() {
                    queue_hashchange(
                        &hashchange_events_for_forward,
                        old_url,
                        session.current().url.clone(),
                    );
                }
            }
            Ok(Value::Undefined)
        }),
    );

    let history_for_go = history.clone();
    let location_for_go = location.clone();
    let window_for_go = window.clone();
    let event_target_for_go = event_target.clone();
    let session_for_go = Arc::clone(&session);
    let hashchange_events_for_go = Arc::clone(&hashchange_events);
    history.set_method(
        "go",
        Arc::new(move |arguments| {
            let delta = match arguments.first() {
                None | Some(Value::Undefined) => 0,
                Some(Value::Number(value)) if value.is_finite() => value.trunc() as i64,
                _ => return Err(JsError::runtime("history.go() requires a finite number")),
            };
            let mut session = lock_history(&session_for_go);
            let target = (session.current as i64 + delta)
                .clamp(0, session.entries.len().saturating_sub(1) as i64)
                as usize;
            if target != session.current {
                let old_url = session.current().url.clone();
                session.current = target;
                sync_history_properties(
                    &history_for_go,
                    &location_for_go,
                    &window_for_go,
                    &session,
                );
                invoke_popstate(
                    &window_for_go,
                    &event_target_for_go,
                    &session.current().state,
                );
                if old_url.fragment() != session.current().url.fragment() {
                    queue_hashchange(
                        &hashchange_events_for_go,
                        old_url,
                        session.current().url.clone(),
                    );
                }
            }
            Ok(Value::Undefined)
        }),
    );

    let history_for_push = history.clone();
    let location_for_push = location.clone();
    let window_for_push = window.clone();
    let session_for_push = Arc::clone(&session);
    history.set_method(
        "pushState",
        Arc::new(move |arguments| {
            let [state, _unused, url @ ..] = arguments else {
                return Err(JsError::runtime(
                    "history.pushState() expects data and an unused title",
                ));
            };
            let state = clone_for_storage(state)?;
            let mut session = lock_history(&session_for_push);
            let new_url = resolve_history_url(&session.current().url, url.first())?;
            let current = session.current;
            session.entries.truncate(current + 1);
            session.entries.push(HistoryEntry {
                url: new_url,
                state,
            });
            session.current += 1;
            sync_history_properties(
                &history_for_push,
                &location_for_push,
                &window_for_push,
                &session,
            );
            Ok(Value::Undefined)
        }),
    );

    let history_for_replace = history.clone();
    let location_for_replace = location.clone();
    let window_for_replace = window.clone();
    let session_for_replace = Arc::clone(&session);
    history.set_method(
        "replaceState",
        Arc::new(move |arguments| {
            let [state, _unused, url @ ..] = arguments else {
                return Err(JsError::runtime(
                    "history.replaceState() expects data and an unused title",
                ));
            };
            let state = clone_for_storage(state)?;
            let mut session = lock_history(&session_for_replace);
            let new_url = resolve_history_url(&session.current().url, url.first())?;
            let current = session.current;
            session.entries[current] = HistoryEntry {
                url: new_url,
                state,
            };
            sync_history_properties(
                &history_for_replace,
                &location_for_replace,
                &window_for_replace,
                &session,
            );
            Ok(Value::Undefined)
        }),
    );

    realm.register_global_value("window", Value::Object(window.clone()))?;
    realm.register_global_function("HashChangeEvent", Arc::new(hashchange_event_constructor))?;
    realm.register_global_value("self", Value::Object(window.clone()))?;
    // The window is the global object: top-level `this`, sloppy-mode
    // functions called without a receiver, and `globalThis` all see it, and
    // global names resolve through its properties.
    realm.register_global_value("globalThis", Value::Object(window.clone()))?;
    realm.register_global_value("history", Value::Object(history.clone()))?;
    realm.register_global_value(
        "structuredClone",
        window
            .get("structuredClone")
            .expect("structuredClone should be installed on Window"),
    )?;
    realm.register_global_value("customElements", Value::Object(custom_elements))?;
    realm.register_global_value("navigator", Value::Object(navigator))?;
    realm.register_global_value(
        "getSelection",
        window
            .get("getSelection")
            .expect("getSelection should be installed on Window"),
    )?;
    realm.register_global_value("performance", Value::Object(performance))?;
    realm.register_global_value("innerWidth", inner_width)?;
    realm.register_global_value("innerHeight", inner_height)?;
    realm.register_global_value(
        "matchMedia",
        window
            .get("matchMedia")
            .expect("matchMedia should be installed on Window"),
    )?;
    realm.register_global_value(
        "setInterval",
        window
            .get("setInterval")
            .expect("setInterval should be installed on Window"),
    )?;
    realm.register_global_value(
        "queueMicrotask",
        window
            .get("queueMicrotask")
            .expect("queueMicrotask should be installed on Window"),
    )?;
    realm.register_global_value(
        "clearInterval",
        window
            .get("clearInterval")
            .expect("clearInterval should be installed on Window"),
    )?;
    realm.register_global_value(
        "clearTimeout",
        window
            .get("clearTimeout")
            .expect("clearTimeout should be installed on Window"),
    )?;
    realm.register_global_value(
        "requestAnimationFrame",
        window
            .get("requestAnimationFrame")
            .expect("requestAnimationFrame should be installed on Window"),
    )?;
    realm.register_global_value(
        "cancelAnimationFrame",
        window
            .get("cancelAnimationFrame")
            .expect("cancelAnimationFrame should be installed on Window"),
    )?;
    Ok(window)
}

fn decode_form_component(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'+' {
            output.push(b' ');
            index += 1;
        } else if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let Ok(value) = u8::from_str_radix(&input[index + 1..index + 3], 16) {
                output.push(value);
                index += 3;
            } else {
                output.push(bytes[index]);
                index += 1;
            }
        } else {
            output.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&output).into_owned()
}

fn encode_form_component(input: &str) -> String {
    let mut output = String::new();
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'*' | b'-' | b'.' | b'_') {
            output.push(char::from(byte));
        } else if byte == b' ' {
            output.push('+');
        } else {
            output.push_str(&format!("%{byte:02X}"));
        }
    }
    output
}

/// Runs callbacks whose `setTimeout()` or `setInterval()` deadlines have elapsed.
///
/// Browser integrations call this from the owning page/event-loop thread.
/// The timer API queues work and never invokes JavaScript from a background
/// thread. The return value is the number of callbacks delivered.
/// Timeout string handlers run only when trusted document configuration permits
/// string compilation. Intervals accept function callbacks only.
pub fn run_window_timers(window: &Object) -> JsResult<usize> {
    let Some(Value::Function(pump)) = window.get("__runTimers") else {
        return Err(JsError::runtime("window timer pump is not installed"));
    };
    match pump.call(&[]) {
        Ok(Value::Number(fired)) => Ok(fired as usize),
        Ok(_) => Err(JsError::runtime("window timer pump returned a non-number")),
        Err(error) => Err(error),
    }
}

/// Returns how long until the Window's earliest `setTimeout()` or
/// `setInterval()` timer is due, or `None` when no timer is pending.
///
/// A zero duration means a timer is already due. Event loops use this to
/// sleep until [`run_window_timers`] has work.
pub fn window_next_timer_delay(window: &Object) -> Option<Duration> {
    let Some(Value::Function(query)) = window.get("__nextTimerDelay") else {
        return None;
    };
    match query.call(&[]) {
        Ok(Value::Number(delay)) if delay >= 0.0 => Some(Duration::from_secs_f64(delay / 1000.0)),
        _ => None,
    }
}

/// Returns whether `window.requestAnimationFrame()` callbacks are waiting
/// for the next frame, which [`run_window_animation_frames`] delivers.
pub fn window_has_animation_frames(window: &Object) -> bool {
    let Some(Value::Function(query)) = window.get("__hasAnimationFrames") else {
        return false;
    };
    matches!(query.call(&[]), Ok(Value::Boolean(true)))
}

/// Dispatches the page's `load` event on its `Window` and runs the resulting
/// microtask checkpoint. Browser integrations should call this once after
/// page scripts and resources have finished loading.
///
/// `window.onload` and `window.addEventListener("load", ...)` listeners run
/// in registration order. The event fires at most once per Window; later
/// calls are no-ops apart from the microtask checkpoint.
pub fn dispatch_window_load(window: &Object) -> JsResult<()> {
    let Some(Value::Function(dispatch)) = window.get("__dispatchLoad") else {
        return Err(JsError::runtime("window load dispatcher is not installed"));
    };
    dispatch.call(&[])?;
    run_window_microtasks(window).map(|_| ())
}

/// Dispatches a trusted, cancelable HTML `beforeunload` event on a Window.
///
/// The return value is `true` when the event was not canceled and `false` when
/// a listener called `preventDefault()`, assigned a non-empty
/// `event.returnValue`, or returned a non-null value from `window.onbeforeunload`.
/// Browser integrations can use `false` to decide whether to present their
/// navigation confirmation UI.
pub fn dispatch_window_beforeunload(window: &Object) -> JsResult<bool> {
    let Some(Value::Function(dispatch)) = window.get("__dispatchBeforeunload") else {
        return Err(JsError::runtime(
            "window beforeunload dispatcher is not installed",
        ));
    };
    match dispatch.call(&[])? {
        Value::Boolean(allowed) => Ok(allowed),
        _ => Err(JsError::runtime(
            "window beforeunload dispatcher returned a non-boolean",
        )),
    }
}

/// Dispatches the page's `unload` event on its `Window` and runs the
/// resulting microtask checkpoint. Browser integrations should call this once
/// when a document is being unloaded. The event is non-bubbling,
/// non-cancelable, and fires at most once per Window; later calls are no-ops
/// apart from the microtask checkpoint.
pub fn dispatch_window_unload(window: &Object) -> JsResult<()> {
    let Some(Value::Function(dispatch)) = window.get("__dispatchUnload") else {
        return Err(JsError::runtime(
            "window unload dispatcher is not installed",
        ));
    };
    dispatch.call(&[])?;
    run_window_microtasks(window).map(|_| ())
}

/// Dispatches a trusted native `keydown` event on a Window.
///
/// `key` and `code` use the UI Events names. `location` is the standard
/// keyboard location value: 0 for standard keys, 1 for the left side, 2 for
/// the right side, and 3 for the numeric keypad.
#[allow(clippy::too_many_arguments)]
pub fn dispatch_window_keydown(
    window: &Object,
    key: &str,
    code: &str,
    location: u32,
    ctrl_key: bool,
    shift_key: bool,
    alt_key: bool,
    meta_key: bool,
    repeat: bool,
) -> JsResult<bool> {
    let Some(Value::Function(dispatch)) = window.get("__dispatchKeydown") else {
        return Err(JsError::runtime(
            "window keydown dispatcher is not installed",
        ));
    };
    match dispatch.call(&[
        Value::String(key.into()),
        Value::String(code.into()),
        Value::Number(location as f64),
        Value::Boolean(ctrl_key),
        Value::Boolean(shift_key),
        Value::Boolean(alt_key),
        Value::Boolean(meta_key),
        Value::Boolean(repeat),
    ])? {
        Value::Boolean(allowed) => Ok(allowed),
        _ => Err(JsError::runtime(
            "window keydown dispatcher returned a non-boolean",
        )),
    }
}

/// Dispatches a trusted native `keyup` event on a Window.
///
/// The event bubbles from the focused element through the document to the
/// Window and is cancelable, matching the UI Events `keyup` definition.
#[allow(clippy::too_many_arguments)]
pub fn dispatch_window_keyup(
    window: &Object,
    key: &str,
    code: &str,
    location: u32,
    ctrl_key: bool,
    shift_key: bool,
    alt_key: bool,
    meta_key: bool,
    repeat: bool,
) -> JsResult<bool> {
    let Some(Value::Function(dispatch)) = window.get("__dispatchKeyup") else {
        return Err(JsError::runtime("window keyup dispatcher is not installed"));
    };
    match dispatch.call(&[
        Value::String(key.into()),
        Value::String(code.into()),
        Value::Number(location as f64),
        Value::Boolean(ctrl_key),
        Value::Boolean(shift_key),
        Value::Boolean(alt_key),
        Value::Boolean(meta_key),
        Value::Boolean(repeat),
    ])? {
        Value::Boolean(allowed) => Ok(allowed),
        _ => Err(JsError::runtime(
            "window keyup dispatcher returned a non-boolean",
        )),
    }
}

/// Dispatches a `resize` event on a Window after its viewport dimensions have
/// changed. The event is non-bubbling and non-cancelable, matching CSSOM View.
pub fn dispatch_window_resize(window: &Object) -> JsResult<()> {
    let Some(Value::Function(dispatch)) = window.get("__dispatchResize") else {
        return Err(JsError::runtime(
            "window resize dispatcher is not installed",
        ));
    };
    dispatch.call(&[]).map(|_| ())
}

/// Runs the Window's microtask checkpoint.
///
/// Browser integrations call this from the owning page/event-loop thread
/// after a JavaScript task or other callback completes. Microtasks queued by a
/// microtask are also run during the same checkpoint. A callback exception is
/// reported and does not prevent later microtasks from running.
pub fn run_window_microtasks(window: &Object) -> JsResult<usize> {
    let Some(Value::Function(pump)) = window.get("__runMicrotasks") else {
        return Err(JsError::runtime("window microtask pump is not installed"));
    };
    match pump.call(&[]) {
        Ok(Value::Number(completed)) => Ok(completed as usize),
        Ok(_) => Err(JsError::runtime(
            "window microtask pump returned a non-number",
        )),
        Err(error) => Err(error),
    }
}

/// Delivers queued `message` events for a Window.
///
/// `postMessage()` queues delivery so scripts can install listeners before the
/// event is dispatched. Browser integrations should call this from the owning
/// page/event-loop thread at a task checkpoint. The return value is the number
/// of messages delivered.
pub fn run_window_messages(window: &Object) -> JsResult<usize> {
    let Some(Value::Function(pump)) = window.get("__runMessages") else {
        return Err(JsError::runtime("window message pump is not installed"));
    };
    match pump.call(&[]) {
        Ok(Value::Number(delivered)) => Ok(delivered as usize),
        Ok(_) => Err(JsError::runtime(
            "window message pump returned a non-number",
        )),
        Err(error) => Err(error),
    }
}

/// Delivers queued `hashchange` events for a Window.
///
/// Browser integrations should call this at a task checkpoint after the
/// synchronous history or fragment-navigation algorithm completes.
pub fn run_window_hashchange_events(window: &Object) -> JsResult<usize> {
    let Some(Value::Function(pump)) = window.get("__runHashchangeEvents") else {
        return Err(JsError::runtime(
            "window hashchange event pump is not installed",
        ));
    };
    match pump.call(&[]) {
        Ok(Value::Number(delivered)) => Ok(delivered as usize),
        Ok(_) => Err(JsError::runtime(
            "window hashchange event pump returned a non-number",
        )),
        Err(error) => Err(error),
    }
}

/// Dispatches a viewport `scroll` event on a Window and runs its microtask
/// checkpoint.
///
/// Browser integrations should call this after the viewport's scroll offset
/// changes. The event is non-bubbling and non-cancelable, as required by
/// CSSOM View. The return value is `Ok(())` after all synchronous listeners
/// and queued microtasks have run.
pub fn dispatch_window_scroll(window: &Object) -> JsResult<()> {
    let Some(Value::Function(dispatch)) = window.get("__dispatchScroll") else {
        return Err(JsError::runtime(
            "window scroll dispatcher is not installed",
        ));
    };
    dispatch.call(&[])?;
    run_window_microtasks(window).map(|_| ())
}

/// Runs the pending `window.requestAnimationFrame()` callbacks for one frame.
///
/// Browser integrations call this from the owning page/event-loop thread
/// immediately before presenting a frame. The callbacks receive the same
/// monotonic timestamp for the frame and callbacks registered during a frame
/// are deferred until the next frame.
pub fn run_window_animation_frames(window: &Object) -> JsResult<usize> {
    let Some(Value::Function(pump)) = window.get("__runAnimationFrames") else {
        return Err(JsError::runtime(
            "window animation frame pump is not installed",
        ));
    };
    match pump.call(&[]) {
        Ok(Value::Number(fired)) => Ok(fired as usize),
        Ok(_) => Err(JsError::runtime(
            "window animation frame pump returned a non-number",
        )),
        Err(error) => Err(error),
    }
}

/// Registers the script-visible window globals using `about:blank` as its URL.
pub fn register_window(realm: &mut Realm) -> JsResult<()> {
    register_window_object(realm, "about:blank", 1.0, None, true).map(|_| ())
}

/// Registers Window globals with the immutable renderer security context's
/// serialized origin exposed as `window.origin` and the global `origin`.
///
/// The origin property follows the current browser API subset and is
/// replaceable by scripts; the security context itself remains owned by the
/// renderer and is not exposed for mutation.
pub fn register_window_with_security_context(
    realm: &mut Realm,
    security_context: RendererSecurityContext,
) -> JsResult<()> {
    let window = register_window_object(realm, "about:blank", 1.0, None, true)?;
    let serialized_origin = security_context.origin().ascii_serialization();
    window.set("origin", Value::String(serialized_origin.clone()));
    window.set(
        "__postMessageOrigin",
        Value::String(serialized_origin.clone()),
    );
    realm.register_global_value("origin", Value::String(serialized_origin))?;
    Ok(())
}

/// Registers the script-visible window globals and returns the shared window
/// object so document bindings can add `document` without replacing it.
///
/// History traversal is implemented for same-document entries. The native
/// browser shell still owns cross-document navigation, so traversing an entry
/// created by a separate loaded document is not routed back to that shell.
pub fn register_window_with_url(realm: &mut Realm, url: &str) -> JsResult<Object> {
    register_window_object(realm, url, 1.0, None, true)
}

/// Registers the script-visible window globals for `url` with the output
/// device scale exposed as the read-only `window.devicePixelRatio` value.
///
/// `device_pixel_ratio` is the number of device pixels per CSS pixel and must
/// be finite and greater than zero. Call this before evaluating page scripts.
pub fn register_window_with_url_and_device_pixel_ratio(
    realm: &mut Realm,
    url: &str,
    device_pixel_ratio: f64,
) -> JsResult<Object> {
    register_window_with_url_device_pixel_ratio_and_viewport(realm, url, device_pixel_ratio, None)
}

/// Registers Window globals with a renderer security context and viewport.
///
/// `viewport` is in CSS pixels; its dimensions are exposed as
/// `window.innerWidth`, `window.innerHeight`, and their global aliases.
pub fn register_window_with_security_context_and_viewport(
    realm: &mut Realm,
    security_context: RendererSecurityContext,
    viewport: ViewportSize,
) -> JsResult<()> {
    register_window_with_security_context(realm, security_context)?;
    register_window_object(realm, "about:blank", 1.0, Some(viewport), true).map(|_| ())
}

/// Registers the script-visible window globals for `url` with the output
/// device scale and, optionally, the viewport exposed to scripts.
///
/// `device_pixel_ratio` is the number of device pixels per CSS pixel and must
/// be finite and greater than zero. `viewport` is in CSS pixels; without one,
/// `window.innerWidth` and `window.innerHeight` are zero. Call this before
/// evaluating page scripts.
pub fn register_window_with_url_device_pixel_ratio_and_viewport(
    realm: &mut Realm,
    url: &str,
    device_pixel_ratio: f64,
    viewport: Option<ViewportSize>,
) -> JsResult<Object> {
    register_window_with_document_policy(realm, url, device_pixel_ratio, viewport, true)
}

/// Registers Window globals with a trusted document string-compilation decision.
///
/// `url` seeds document history. `device_pixel_ratio` is the number of device
/// pixels per CSS pixel and must be finite and positive; `viewport` uses CSS
/// pixels, with absent dimensions exposed as zero. Call before page scripts.
///
/// Set `allow_string_compilation` from the browser's enforced CSP decision.
/// When false, string timeout handlers fail at scheduling and cannot execute;
/// function callbacks remain available. The decision is captured by host
/// closures and cannot be changed through script-visible Window properties.
/// Intervals currently accept functions only, regardless of this decision.
/// Existing registration helpers permit string compilation by default.
pub fn register_window_with_document_policy(
    realm: &mut Realm,
    url: &str,
    device_pixel_ratio: f64,
    viewport: Option<ViewportSize>,
    allow_string_compilation: bool,
) -> JsResult<Object> {
    if !device_pixel_ratio.is_finite() || device_pixel_ratio <= 0.0 {
        return Err(JsError::runtime(
            "window.devicePixelRatio must be finite and greater than zero",
        ));
    }
    register_window_object(
        realm,
        url,
        device_pixel_ratio,
        viewport,
        allow_string_compilation,
    )
}
