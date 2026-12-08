//! Window members that pages feature-test and use for scheduling and
//! instrumentation:
//!
//! - the `Window` interface (`window instanceof Window`,
//!   `Window.prototype`), with `Window.prototype` inheriting from
//!   `EventTarget.prototype`;
//! - `requestIdleCallback()`/`cancelIdleCallback()`;
//! - the performance timeline: `performance.mark()`, `measure()`,
//!   `getEntries()`, `getEntriesByType()`, `getEntriesByName()`,
//!   `clearMarks()`, `clearMeasures()`, `toJSON()`, a `navigation` entry,
//!   legacy `performance.timing`/`navigation`, and `PerformanceObserver`;
//! - `navigator.userAgentData` (User-Agent Client Hints), `onLine`,
//!   `cookieEnabled`, `hardwareConcurrency`, `platform`, `vendor`,
//!   `maxTouchPoints`, `webdriver`, `doNotTrack`, `pdfViewerEnabled`, and
//!   `javaEnabled()`;
//! - `screen`, `visualViewport`, `isSecureContext`, `name`, `status`,
//!   `closed`, `length`, `top`, `parent`, `frames`, `opener`, `outerWidth`,
//!   `outerHeight`, `screenX`, `screenY`, `scrollTo()`/`scroll()`/
//!   `scrollBy()`, `focus()`, `blur()`, `print()`, `stop()`.
//!
//! Limitations:
//! - Idle callbacks run from a short timer rather than real idle periods;
//!   `timeRemaining()` reports a fixed 50 ms budget.
//! - The timeline only records marks, measures, and the navigation entry;
//!   resource, paint, and long-task entries are never produced, so observers
//!   of those types are never called. Observer callbacks for new marks and
//!   measures run from a zero-delay timer.
//! - `window.scrollTo()` and friends here are no-ops unless the shell
//!   installed real scrolling; `screen` reports the viewport size.

use std::sync::{Arc, Mutex};

use js::{Function, JsError, JsResult, Object, Realm, Value};

use crate::interfaces;

/// One `PerformanceEntry`.
#[derive(Clone)]
struct Entry {
    name: String,
    entry_type: &'static str,
    start_time: f64,
    duration: f64,
    detail: Value,
}

/// A registered `PerformanceObserver`.
struct Observer {
    /// Observing keeps the observer alive, as in browsers, until
    /// `disconnect()`.
    object: Object,
    callback: Function,
    types: Vec<String>,
    buffer: Vec<Entry>,
}

/// The per-Window performance timeline.
#[derive(Default)]
struct Timeline {
    entries: Vec<Entry>,
    observers: Vec<Observer>,
    /// Whether a delivery task for observers is already queued.
    delivery_queued: bool,
}

/// Entry types this timeline can produce.
const SUPPORTED_ENTRY_TYPES: &[&str] = &["mark", "measure", "navigation"];

fn entry_object(entry: &Entry) -> Value {
    let prototype = interfaces::shared_prototype(match entry.entry_type {
        "mark" => "PerformanceMark",
        "measure" => "PerformanceMeasure",
        "navigation" => "PerformanceNavigationTiming",
        _ => "PerformanceEntry",
    });
    let object = Object::with_prototype(Some(prototype));
    object.set("name", Value::String(entry.name.clone()));
    object.set("entryType", Value::String(entry.entry_type.into()));
    object.set("startTime", Value::Number(entry.start_time));
    object.set("duration", Value::Number(entry.duration));
    object.set("detail", entry.detail.clone());
    let json = Object::new();
    for key in ["name", "entryType", "startTime", "duration"] {
        json.set(key, object.get(key).unwrap_or(Value::Undefined));
    }
    object.set_method("toJSON", Arc::new(move |_| Ok(Value::Object(json.clone()))));
    Value::Object(object)
}

fn entry_list(entries: &[Entry]) -> Value {
    interfaces::array(entries.iter().map(entry_object).collect())
}

fn number_argument(value: Option<&Value>) -> Option<f64> {
    match value {
        Some(Value::Number(number)) => Some(*number),
        _ => None,
    }
}

/// Wraps the performance clock and timeline of one Window.
#[derive(Clone)]
struct Performance {
    now: Function,
    evaluator: js::ScriptEvaluator,
    timeline: Arc<Mutex<Timeline>>,
    set_timeout: Option<Function>,
}

impl Performance {
    fn now(&self) -> f64 {
        match self.now.call_with_this(Value::Undefined, &[]) {
            Ok(Value::Number(now)) => now,
            _ => 0.0,
        }
    }

    /// The start time of the newest mark named `name`, for `measure()`.
    fn mark_time(&self, name: &Value) -> JsResult<f64> {
        if let Value::Number(time) = name {
            return Ok(*time);
        }
        let name = name.to_string();
        if name == "navigationStart" {
            return Ok(0.0);
        }
        self.timeline
            .lock()
            .unwrap()
            .entries
            .iter()
            .rev()
            .find(|entry| entry.entry_type == "mark" && entry.name == name)
            .map(|entry| entry.start_time)
            .ok_or_else(|| {
                JsError::thrown(crate::abort::dom_exception(
                    "SyntaxError",
                    &format!("The mark '{name}' does not exist."),
                ))
            })
    }

    /// Adds `entry` and queues delivery to interested observers.
    fn record(&self, entry: Entry) {
        let queue = {
            let mut timeline = self.timeline.lock().unwrap();
            timeline.entries.push(entry.clone());
            let mut interested = false;
            for observer in &mut timeline.observers {
                if observer.types.iter().any(|kind| kind == entry.entry_type) {
                    observer.buffer.push(entry.clone());
                    interested = true;
                }
            }
            let queue = interested && !timeline.delivery_queued;
            timeline.delivery_queued |= queue;
            queue
        };
        if queue {
            self.queue_delivery();
        }
    }

    fn queue_delivery(&self) {
        let performance = self.clone();
        let task = Function::from_host(
            "performanceObserverDelivery",
            Arc::new(move |_| {
                performance.deliver();
                Ok(Value::Undefined)
            }),
        );
        match &self.set_timeout {
            Some(set_timeout) => {
                if let Err(error) = set_timeout.call(&[Value::Function(task), Value::Number(0.0)]) {
                    log::warn!("PerformanceObserver delivery could not be queued: {error}");
                }
            }
            None => self.deliver(),
        }
    }

    /// Calls every observer with a non-empty buffer.
    fn deliver(&self) {
        let pending: Vec<(Object, Function, Vec<Entry>)> = {
            let mut timeline = self.timeline.lock().unwrap();
            timeline.delivery_queued = false;
            timeline
                .observers
                .iter_mut()
                .filter(|observer| !observer.buffer.is_empty())
                .map(|observer| {
                    (
                        observer.object.clone(),
                        observer.callback.clone(),
                        std::mem::take(&mut observer.buffer),
                    )
                })
                .collect()
        };
        for (object, callback, entries) in pending {
            let list = entry_list_object(entries);
            if let Err(error) = self.evaluator.call_with_this_reentrant(
                &callback,
                Value::Object(object.clone()),
                &[list, Value::Object(object)],
            ) {
                log::warn!("PerformanceObserver callback threw: {error}");
            }
        }
    }
}

/// A `PerformanceObserverEntryList` over `entries`.
fn entry_list_object(entries: Vec<Entry>) -> Value {
    let list = Object::new();
    let all = entries.clone();
    list.set_method("getEntries", Arc::new(move |_| Ok(entry_list(&all))));
    let by_type = entries.clone();
    list.set_method(
        "getEntriesByType",
        Arc::new(move |arguments| {
            let kind = arguments.first().map(Value::to_string).unwrap_or_default();
            let matching: Vec<Entry> = by_type
                .iter()
                .filter(|entry| entry.entry_type == kind)
                .cloned()
                .collect();
            Ok(entry_list(&matching))
        }),
    );
    list.set_method(
        "getEntriesByName",
        Arc::new(move |arguments| {
            let name = arguments.first().map(Value::to_string).unwrap_or_default();
            let kind = arguments.get(1).map(Value::to_string);
            let matching: Vec<Entry> = entries
                .iter()
                .filter(|entry| {
                    entry.name == name && kind.as_ref().is_none_or(|kind| kind == entry.entry_type)
                })
                .cloned()
                .collect();
            Ok(entry_list(&matching))
        }),
    );
    Value::Object(list)
}

fn install_timeline(
    realm: &mut Realm,
    window: &Object,
    performance_object: &Object,
) -> JsResult<()> {
    let Some(Value::Function(now)) = performance_object.get("now") else {
        return Ok(());
    };
    let set_timeout = match window.get("setTimeout") {
        Some(Value::Function(function)) => Some(function),
        _ => None,
    };
    let performance = Performance {
        now,
        evaluator: realm.script_evaluator(),
        timeline: Arc::new(Mutex::new(Timeline::default())),
        set_timeout,
    };
    performance.timeline.lock().unwrap().entries.push(Entry {
        name: window
            .get("location")
            .and_then(|location| match location {
                Value::Object(location) => location.get("href"),
                _ => None,
            })
            .map(|href| href.to_string())
            .unwrap_or_default(),
        entry_type: "navigation",
        start_time: 0.0,
        duration: 0.0,
        detail: Value::Null,
    });

    let mark = performance.clone();
    performance_object.set_method(
        "mark",
        Arc::new(move |arguments| {
            let name = arguments
                .first()
                .map(Value::to_string)
                .ok_or_else(|| JsError::thrown(interfaces::type_error("mark() requires a name")))?;
            let options = match arguments.get(1) {
                Some(Value::Object(options)) => Some(options.clone()),
                _ => None,
            };
            let start_time = options
                .as_ref()
                .and_then(|options| number_argument(options.get("startTime").as_ref()))
                .unwrap_or_else(|| mark.now());
            let detail = options
                .and_then(|options| options.get("detail"))
                .unwrap_or(Value::Null);
            let entry = Entry {
                name,
                entry_type: "mark",
                start_time,
                duration: 0.0,
                detail,
            };
            mark.record(entry.clone());
            Ok(entry_object(&entry))
        }),
    );
    let measure = performance.clone();
    performance_object.set_method(
        "measure",
        Arc::new(move |arguments| {
            let name = arguments.first().map(Value::to_string).ok_or_else(|| {
                JsError::thrown(interfaces::type_error("measure() requires a name"))
            })?;
            let (start, end, detail) = match arguments.get(1) {
                Some(Value::Object(options)) => (
                    options.get("start"),
                    options.get("end"),
                    options.get("detail").unwrap_or(Value::Null),
                ),
                Some(Value::Undefined) | None => (None, None, Value::Null),
                Some(start) => (Some(start.clone()), arguments.get(2).cloned(), Value::Null),
            };
            let start_time = match start {
                Some(Value::Undefined) | None => 0.0,
                Some(start) => measure.mark_time(&start)?,
            };
            let end_time = match end {
                Some(Value::Undefined) | None => measure.now(),
                Some(end) => measure.mark_time(&end)?,
            };
            let entry = Entry {
                name,
                entry_type: "measure",
                start_time,
                duration: end_time - start_time,
                detail,
            };
            measure.record(entry.clone());
            Ok(entry_object(&entry))
        }),
    );
    let all = performance.clone();
    performance_object.set_method(
        "getEntries",
        Arc::new(move |_| Ok(entry_list(&all.timeline.lock().unwrap().entries))),
    );
    let by_type = performance.clone();
    performance_object.set_method(
        "getEntriesByType",
        Arc::new(move |arguments| {
            let kind = arguments.first().map(Value::to_string).unwrap_or_default();
            let timeline = by_type.timeline.lock().unwrap();
            let matching: Vec<Entry> = timeline
                .entries
                .iter()
                .filter(|entry| entry.entry_type == kind)
                .cloned()
                .collect();
            Ok(entry_list(&matching))
        }),
    );
    let by_name = performance.clone();
    performance_object.set_method(
        "getEntriesByName",
        Arc::new(move |arguments| {
            let name = arguments.first().map(Value::to_string).unwrap_or_default();
            let kind = arguments.get(1).map(Value::to_string);
            let timeline = by_name.timeline.lock().unwrap();
            let matching: Vec<Entry> = timeline
                .entries
                .iter()
                .filter(|entry| {
                    entry.name == name && kind.as_ref().is_none_or(|kind| kind == entry.entry_type)
                })
                .cloned()
                .collect();
            Ok(entry_list(&matching))
        }),
    );
    for (method, kind) in [("clearMarks", "mark"), ("clearMeasures", "measure")] {
        let clear = performance.clone();
        performance_object.set_method(
            method,
            Arc::new(move |arguments| {
                let name = match arguments.first() {
                    None | Some(Value::Undefined) => None,
                    Some(name) => Some(name.to_string()),
                };
                clear.timeline.lock().unwrap().entries.retain(|entry| {
                    entry.entry_type != kind
                        || name.as_ref().is_some_and(|name| *name != entry.name)
                });
                Ok(Value::Undefined)
            }),
        );
    }
    for method in ["clearResourceTimings", "setResourceTimingBufferSize"] {
        performance_object.set_method(method, Arc::new(|_| Ok(Value::Undefined)));
    }
    let time_origin = performance_object
        .get("timeOrigin")
        .and_then(|value| match value {
            Value::Number(origin) => Some(origin),
            _ => None,
        })
        .unwrap_or(0.0);
    let timing = Object::new();
    for name in [
        "navigationStart",
        "fetchStart",
        "domainLookupStart",
        "domainLookupEnd",
        "connectStart",
        "connectEnd",
        "requestStart",
        "responseStart",
        "responseEnd",
        "domLoading",
        "domInteractive",
        "domContentLoadedEventStart",
        "domContentLoadedEventEnd",
        "domComplete",
        "loadEventStart",
        "loadEventEnd",
    ] {
        timing.set(name, Value::Number(time_origin.floor()));
    }
    for name in [
        "unloadEventStart",
        "unloadEventEnd",
        "redirectStart",
        "redirectEnd",
        "secureConnectionStart",
    ] {
        timing.set(name, Value::Number(0.0));
    }
    performance_object.set("timing", Value::Object(timing));
    let navigation = Object::new();
    navigation.set("type", Value::Number(0.0));
    navigation.set("redirectCount", Value::Number(0.0));
    performance_object.set("navigation", Value::Object(navigation));
    let json_object = performance_object.downgrade();
    performance_object.set_method(
        "toJSON",
        Arc::new(move |_| {
            let json = Object::new();
            if let Some(performance) = json_object.upgrade() {
                json.set(
                    "timeOrigin",
                    performance.get("timeOrigin").unwrap_or(Value::Undefined),
                );
                json.set(
                    "timing",
                    performance.get("timing").unwrap_or(Value::Undefined),
                );
            }
            Ok(Value::Object(json))
        }),
    );

    // PerformanceObserver.
    let observer_prototype = Object::new();
    let observe = performance.clone();
    observer_prototype.set_method(
        "observe",
        Arc::new(move |arguments| {
            let Value::Object(this) = js::runtime::host_this() else {
                return Err(interfaces::illegal_invocation());
            };
            let Some(Value::Object(options)) = arguments.first() else {
                return Err(JsError::thrown(interfaces::type_error(
                    "PerformanceObserver.observe() requires options",
                )));
            };
            let mut types: Vec<String> = match options.get("entryTypes") {
                Some(Value::Array(list)) => (0..list.len())
                    .filter_map(|index| list.get(&index.to_string()))
                    .map(|value| value.to_string())
                    .collect(),
                _ => Vec::new(),
            };
            if let Some(kind) = options.get("type") {
                types.push(kind.to_string());
            }
            let buffered = matches!(options.get("buffered"), Some(Value::Boolean(true)));
            let Some(callback) = this.internal::<Function>() else {
                return Err(interfaces::illegal_invocation());
            };
            let backlog: Vec<Entry> = {
                let mut timeline = observe.timeline.lock().unwrap();
                let backlog = if buffered {
                    timeline
                        .entries
                        .iter()
                        .filter(|entry| types.iter().any(|kind| kind == entry.entry_type))
                        .cloned()
                        .collect()
                } else {
                    Vec::new()
                };
                match timeline
                    .observers
                    .iter_mut()
                    .find(|observer| observer.object == this)
                {
                    Some(observer) => {
                        for kind in types {
                            if !observer.types.contains(&kind) {
                                observer.types.push(kind);
                            }
                        }
                        observer.buffer.extend(backlog.iter().cloned());
                    }
                    None => timeline.observers.push(Observer {
                        object: this.clone(),
                        callback: (*callback).clone(),
                        types,
                        buffer: backlog.clone(),
                    }),
                }
                backlog
            };
            if !backlog.is_empty() {
                let queue = {
                    let mut timeline = observe.timeline.lock().unwrap();
                    let queue = !timeline.delivery_queued;
                    timeline.delivery_queued = true;
                    queue
                };
                if queue {
                    observe.queue_delivery();
                }
            }
            Ok(Value::Undefined)
        }),
    );
    let disconnect = performance.clone();
    observer_prototype.set_method(
        "disconnect",
        Arc::new(move |_| {
            if let Value::Object(this) = js::runtime::host_this() {
                disconnect
                    .timeline
                    .lock()
                    .unwrap()
                    .observers
                    .retain(|observer| observer.object != this);
            }
            Ok(Value::Undefined)
        }),
    );
    let take = performance.clone();
    observer_prototype.set_method(
        "takeRecords",
        Arc::new(move |_| {
            let Value::Object(this) = js::runtime::host_this() else {
                return Ok(interfaces::array(Vec::new()));
            };
            let mut timeline = take.timeline.lock().unwrap();
            let records = timeline
                .observers
                .iter_mut()
                .find(|observer| observer.object == this)
                .map(|observer| std::mem::take(&mut observer.buffer))
                .unwrap_or_default();
            Ok(entry_list(&records))
        }),
    );
    let constructor_prototype = observer_prototype.clone();
    let constructor = Function::from_host_constructor(
        "PerformanceObserver",
        Arc::new(|_| {
            Err(JsError::thrown(interfaces::type_error(
                "Failed to construct 'PerformanceObserver': Please use the 'new' operator",
            )))
        }),
        Arc::new(move |arguments| {
            let Some(Value::Function(callback)) = arguments.first() else {
                return Err(JsError::thrown(interfaces::type_error(
                    "PerformanceObserver requires a callback",
                )));
            };
            let object = Object::with_prototype(Some(constructor_prototype.clone()));
            object.set_internal(Arc::new(callback.clone()));
            Ok(Value::Object(object))
        }),
    );
    interfaces::attach(&constructor, &observer_prototype);
    constructor.set_read_only_property(
        "supportedEntryTypes",
        interfaces::array(
            SUPPORTED_ENTRY_TYPES
                .iter()
                .map(|kind| Value::String((*kind).into()))
                .collect(),
        ),
    );
    interfaces::expose(realm, "PerformanceObserver", Value::Function(constructor))?;
    let entry_prototype = interfaces::shared_prototype("PerformanceEntry");
    for (name, parent) in [
        ("PerformanceEntry", None),
        ("PerformanceMark", Some(&entry_prototype)),
        ("PerformanceMeasure", Some(&entry_prototype)),
        ("PerformanceNavigationTiming", Some(&entry_prototype)),
    ] {
        let prototype = interfaces::shared_prototype(name);
        if let Some(parent) = parent {
            prototype.set_prototype(Some(parent.clone()));
        }
        let constructor = Function::from_host_constructor(
            name,
            Arc::new(|_| {
                Err(JsError::thrown(interfaces::type_error(
                    "Illegal constructor",
                )))
            }),
            Arc::new(|_| {
                Err(JsError::thrown(interfaces::type_error(
                    "Illegal constructor",
                )))
            }),
        );
        interfaces::attach(&constructor, &prototype);
        interfaces::expose(realm, name, Value::Function(constructor))?;
    }
    Ok(())
}

fn install_idle_callbacks(realm: &mut Realm, window: &Object) -> JsResult<()> {
    let (Some(Value::Function(set_timeout)), Some(Value::Function(clear_timeout))) =
        (window.get("setTimeout"), window.get("clearTimeout"))
    else {
        return Ok(());
    };
    let evaluator = realm.script_evaluator();
    let request = Function::from_host(
        "requestIdleCallback",
        Arc::new(move |arguments| {
            let Some(Value::Function(callback)) = arguments.first().cloned() else {
                return Err(JsError::thrown(interfaces::type_error(
                    "requestIdleCallback() requires a callback",
                )));
            };
            let evaluator = evaluator.clone();
            let task = Function::from_host(
                "idleCallback",
                Arc::new(move |_| {
                    let deadline = Object::new();
                    deadline.set("didTimeout", Value::Boolean(false));
                    deadline.set_method("timeRemaining", Arc::new(|_| Ok(Value::Number(50.0))));
                    evaluator.call_with_this_reentrant(
                        &callback,
                        Value::Undefined,
                        &[Value::Object(deadline)],
                    )
                }),
            );
            set_timeout.call(&[Value::Function(task), Value::Number(1.0)])
        }),
    );
    let cancel = Function::from_host(
        "cancelIdleCallback",
        Arc::new(move |arguments| clear_timeout.call(arguments)),
    );
    interfaces::expose(realm, "requestIdleCallback", Value::Function(request))?;
    interfaces::expose(realm, "cancelIdleCallback", Value::Function(cancel))?;
    Ok(())
}

/// The `navigator.platform` string for the build platform.
fn platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "MacIntel"
    } else if cfg!(target_os = "windows") {
        "Win32"
    } else {
        "Linux x86_64"
    }
}

/// The `userAgentData.platform` brand for the build platform.
fn client_hint_platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "macOS"
    } else if cfg!(target_os = "windows") {
        "Windows"
    } else {
        "Linux"
    }
}

fn brands() -> Value {
    let brand = |name: &str, version: &str| {
        let object = Object::new();
        object.set("brand", Value::String(name.into()));
        object.set("version", Value::String(version.into()));
        Value::Object(object)
    };
    interfaces::array(vec![
        brand("Chromium", common::user_agent::CHROMIUM_MAJOR_VERSION),
        brand("byui-browser", env!("CARGO_PKG_VERSION_MAJOR")),
        brand("Not_A Brand", "99"),
    ])
}

fn install_navigator(navigator: &Object) {
    let user_agent_data = Object::new();
    user_agent_data.set("brands", brands());
    user_agent_data.set("mobile", Value::Boolean(false));
    user_agent_data.set("platform", Value::String(client_hint_platform().into()));
    user_agent_data.set_method(
        "getHighEntropyValues",
        Arc::new(|arguments| {
            let values = Object::new();
            values.set("brands", brands());
            values.set("mobile", Value::Boolean(false));
            values.set("platform", Value::String(client_hint_platform().into()));
            let requested: Vec<String> = match arguments.first() {
                Some(Value::Array(list)) => (0..list.len())
                    .filter_map(|index| list.get(&index.to_string()))
                    .map(|value| value.to_string())
                    .collect(),
                _ => Vec::new(),
            };
            for hint in requested {
                let value = match hint.as_str() {
                    "architecture" => Value::String(
                        if cfg!(target_arch = "aarch64") {
                            "arm"
                        } else {
                            "x86"
                        }
                        .into(),
                    ),
                    "bitness" => Value::String("64".into()),
                    "model" | "platformVersion" => Value::String(String::new()),
                    "uaFullVersion" => Value::String(format!(
                        "{}.0.0.0",
                        common::user_agent::CHROMIUM_MAJOR_VERSION
                    )),
                    "fullVersionList" => brands(),
                    "wow64" => Value::Boolean(false),
                    "formFactors" => interfaces::array(vec![Value::String("Desktop".into())]),
                    _ => continue,
                };
                values.set(hint, value);
            }
            Ok(crate::fetch::fulfilled(Value::Object(values)))
        }),
    );
    let json = user_agent_data.downgrade();
    user_agent_data.set_method(
        "toJSON",
        Arc::new(move |_| {
            let object = Object::new();
            if let Some(data) = json.upgrade() {
                for key in ["brands", "mobile", "platform"] {
                    object.set(key, data.get(key).unwrap_or(Value::Undefined));
                }
            }
            Ok(Value::Object(object))
        }),
    );
    navigator.set_read_only("userAgentData", Value::Object(user_agent_data));
    for (name, value) in [
        ("onLine", Value::Boolean(true)),
        ("cookieEnabled", Value::Boolean(true)),
        ("webdriver", Value::Boolean(false)),
        ("pdfViewerEnabled", Value::Boolean(false)),
        (
            "hardwareConcurrency",
            Value::Number(
                std::thread::available_parallelism().map_or(4, std::num::NonZero::get) as f64,
            ),
        ),
        ("maxTouchPoints", Value::Number(0.0)),
        ("platform", Value::String(platform().into())),
        ("vendor", Value::String("Google Inc.".into())),
        ("vendorSub", Value::String(String::new())),
        ("product", Value::String("Gecko".into())),
        ("productSub", Value::String("20030107".into())),
        ("appName", Value::String("Netscape".into())),
        ("appCodeName", Value::String("Mozilla".into())),
        ("doNotTrack", Value::Null),
    ] {
        if !navigator.contains_key(name) {
            navigator.set_read_only(name, value);
        }
    }
    if !navigator.contains_key("appVersion") {
        let user_agent = common::USER_AGENT;
        navigator.set_read_only(
            "appVersion",
            Value::String(
                user_agent
                    .strip_prefix("Mozilla/")
                    .unwrap_or(user_agent)
                    .into(),
            ),
        );
    }
    navigator.set_method("javaEnabled", Arc::new(|_| Ok(Value::Boolean(false))));
    if !navigator.contains_key("plugins") {
        navigator.set_read_only("plugins", interfaces::array(Vec::new()));
        navigator.set_read_only("mimeTypes", interfaces::array(Vec::new()));
    }
}

fn install_window_members(realm: &mut Realm, window: &Object) -> JsResult<()> {
    let number = |name: &str| match window.get(name) {
        Some(Value::Number(value)) => value,
        _ => 0.0,
    };
    let (width, height) = (number("innerWidth"), number("innerHeight"));
    let screen = Object::with_prototype(Some(interfaces::shared_prototype("Screen")));
    for (name, value) in [
        ("width", width),
        ("height", height),
        ("availWidth", width),
        ("availHeight", height),
        ("availLeft", 0.0),
        ("availTop", 0.0),
        ("colorDepth", 24.0),
        ("pixelDepth", 24.0),
    ] {
        screen.set_read_only(name, Value::Number(value));
    }
    let orientation = Object::new();
    orientation.set(
        "type",
        Value::String(
            if width >= height {
                "landscape-primary"
            } else {
                "portrait-primary"
            }
            .into(),
        ),
    );
    orientation.set("angle", Value::Number(0.0));
    orientation.set_method("addEventListener", Arc::new(|_| Ok(Value::Undefined)));
    orientation.set_method("removeEventListener", Arc::new(|_| Ok(Value::Undefined)));
    screen.set_read_only("orientation", Value::Object(orientation));
    interfaces::expose(realm, "screen", Value::Object(screen))?;

    let viewport = Object::new();
    for (name, value) in [
        ("width", width),
        ("height", height),
        ("scale", 1.0),
        ("offsetLeft", 0.0),
        ("offsetTop", 0.0),
        ("pageLeft", 0.0),
        ("pageTop", 0.0),
    ] {
        viewport.set(name, Value::Number(value));
    }
    viewport.set_method("addEventListener", Arc::new(|_| Ok(Value::Undefined)));
    viewport.set_method("removeEventListener", Arc::new(|_| Ok(Value::Undefined)));
    interfaces::expose(realm, "visualViewport", Value::Object(viewport))?;

    let secure = window
        .get("location")
        .and_then(|location| match location {
            Value::Object(location) => location.get("protocol"),
            _ => None,
        })
        .is_none_or(|protocol| protocol.to_string() != "http:");
    for (name, value) in [
        ("isSecureContext", Value::Boolean(secure)),
        ("name", Value::String(String::new())),
        ("status", Value::String(String::new())),
        ("closed", Value::Boolean(false)),
        ("length", Value::Number(0.0)),
        ("opener", Value::Null),
        ("outerWidth", Value::Number(width)),
        ("outerHeight", Value::Number(height)),
        ("screenX", Value::Number(0.0)),
        ("screenY", Value::Number(0.0)),
        ("screenLeft", Value::Number(0.0)),
        ("screenTop", Value::Number(0.0)),
        ("pageXOffset", Value::Number(0.0)),
    ] {
        if !window.contains_key(name) {
            interfaces::expose(realm, name, value)?;
        }
    }
    for name in ["top", "parent", "frames"] {
        if !window.contains_key(name) {
            interfaces::expose(realm, name, Value::Object(window.clone()))?;
        }
    }
    for name in [
        "scrollTo", "scroll", "scrollBy", "focus", "blur", "print", "stop", "moveTo", "resizeTo",
    ] {
        if window.get(name).is_none() {
            let function = Function::from_host(name, Arc::new(|_| Ok(Value::Undefined)));
            interfaces::expose(realm, name, Value::Function(function))?;
        }
    }
    Ok(())
}

/// Whether a property-value pair is one this engine claims to support in
/// `CSS.supports()`.
///
/// Limitation: this is a heuristic rather than a parse: any well-formed
/// declaration is reported as supported, except the scroll-driven
/// animation, anchor positioning, and view-transition features the engine
/// lacks.
fn css_declaration_supported(property: &str, value: &str) -> bool {
    let property = property.trim().to_ascii_lowercase();
    let value = value.trim().to_ascii_lowercase();
    if property.is_empty()
        || value.is_empty()
        || !property
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return false;
    }
    if property.starts_with("--") {
        return true;
    }
    const UNSUPPORTED_PROPERTIES: &[&str] =
        &["timeline", "anchor", "view-transition", "position-try"];
    const UNSUPPORTED_VALUES: &[&str] = &["scroll(", "view(", "anchor(", "anchor-size("];
    !UNSUPPORTED_PROPERTIES
        .iter()
        .any(|part| property.contains(part))
        && !UNSUPPORTED_VALUES.iter().any(|part| value.contains(part))
}

/// `CSS.supports(conditionText)` for one parenthesized declaration or a bare
/// `property: value`; `selector()` conditions are assumed supported.
fn css_condition_supported(condition: &str) -> bool {
    let condition = condition.trim();
    if condition.starts_with("selector(") {
        return true;
    }
    let inner = condition
        .strip_prefix('(')
        .and_then(|rest| rest.strip_suffix(')'))
        .unwrap_or(condition);
    match inner.split_once(':') {
        Some((property, value)) => css_declaration_supported(property, value),
        None => false,
    }
}

/// The `CSS.escape()` algorithm from CSSOM.
fn css_escape(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut output = String::new();
    for (index, &c) in chars.iter().enumerate() {
        let code = c as u32;
        if code == 0 {
            output.push('\u{FFFD}');
        } else if (1..=0x1f).contains(&code)
            || code == 0x7f
            || (index == 0 && c.is_ascii_digit())
            || (index == 1 && c.is_ascii_digit() && chars[0] == '-')
        {
            output.push_str(&format!("\\{code:x} "));
        } else if index == 0 && c == '-' && chars.len() == 1 {
            output.push_str("\\-");
        } else if code >= 0x80 || c == '-' || c == '_' || c.is_ascii_alphanumeric() {
            output.push(c);
        } else {
            output.push('\\');
            output.push(c);
        }
    }
    output
}

fn install_css_namespace(realm: &mut Realm) -> JsResult<()> {
    let css = Object::new();
    css.set_method(
        "supports",
        Arc::new(|arguments| {
            Ok(Value::Boolean(match arguments {
                [property, value, ..] => {
                    css_declaration_supported(&property.to_string(), &value.to_string())
                }
                [condition] => css_condition_supported(&condition.to_string()),
                [] => false,
            }))
        }),
    );
    css.set_method(
        "escape",
        Arc::new(|arguments| {
            let input = arguments.first().map(Value::to_string).unwrap_or_default();
            Ok(Value::String(css_escape(&input)))
        }),
    );
    css.set_method("registerProperty", Arc::new(|_| Ok(Value::Undefined)));
    interfaces::expose(realm, "CSS", Value::Object(css))
}

/// Installs the `Window` interface object and links `window` to it.
fn install_window_interface(realm: &mut Realm, window: &Object) -> JsResult<()> {
    let event_target = crate::node::event_target_prototype(realm)?;
    let (constructor, prototype) = interfaces::define("Window", Some(&event_target), None);
    window.set_prototype(Some(prototype));
    interfaces::expose(realm, "Window", Value::Function(constructor))
}

/// Installs everything this module provides on a freshly registered
/// Window.
pub(crate) fn install(realm: &mut Realm, window: &Object, navigator: &Object) -> JsResult<()> {
    install_window_interface(realm, window)?;
    if let Some(Value::Object(performance)) = window.get("performance") {
        install_timeline(realm, window, &performance)?;
    }
    install_idle_callbacks(realm, window)?;
    install_navigator(navigator);
    install_window_members(realm, window)?;
    install_css_namespace(realm)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use js::{Realm, Value};

    fn realm() -> (Realm, js::Object) {
        let mut realm = Realm::new();
        let window = crate::register_window_with_url(&mut realm, "https://example.test/").unwrap();
        (realm, window)
    }

    #[test]
    fn css_namespace_supports_and_escapes() {
        let (realm, _) = realm();
        assert_eq!(
            realm.evaluate_script(
                "[CSS.supports('display', 'grid'), CSS.supports('(color: red)'),\
                  CSS.supports('animation-timeline: scroll()'), CSS.supports('view-timeline: --foo'),\
                  CSS.escape('1a.b#c'), CSS.escape('-')].join()"
            ),
            Ok(Value::String("true,true,false,false,\\31 a\\.b\\#c,\\-".into()))
        );
    }

    #[test]
    fn window_is_an_event_target_instance() {
        let (realm, _) = realm();
        assert_eq!(
            realm.evaluate_script(
                "[window instanceof Window, window instanceof EventTarget, typeof Window.prototype,\
                  screen.width >= 0, top === window, typeof visualViewport.scale].join()"
            ),
            Ok(Value::String("true,true,object,true,true,number".into()))
        );
    }

    #[test]
    fn performance_timeline_records_marks_and_measures() {
        let (realm, window) = realm();
        assert_eq!(
            realm.evaluate_script(
                "var seen = [];\
                 new PerformanceObserver(function (list) {\
                   list.getEntries().forEach(function (e) { seen.push(e.entryType + ':' + e.name); });\
                 }).observe({entryTypes: ['mark', 'measure']});\
                 performance.mark('a', {startTime: 1}); performance.mark('b', {startTime: 4});\
                 var m = performance.measure('a-b', 'a', 'b');\
                 [m.duration, performance.getEntriesByType('mark').length,\
                  performance.getEntriesByName('a')[0].startTime,\
                  performance.getEntriesByType('navigation').length,\
                  PerformanceObserver.supportedEntryTypes.indexOf('mark') >= 0].join()"
            ),
            Ok(Value::String("3,2,1,1,true".into()))
        );
        crate::run_window_timers(&window).unwrap();
        assert_eq!(
            realm.evaluate_script("seen.join()"),
            Ok(Value::String("mark:a,mark:b,measure:a-b".into()))
        );
    }

    #[test]
    fn idle_callbacks_and_client_hints_are_available() {
        let (realm, window) = realm();
        realm
            .evaluate_script(
                "var idle = 'pending'; requestIdleCallback(function (d) {\
                   idle = d.didTimeout + ':' + (d.timeRemaining() > 0); });\
                 var hints = ''; navigator.userAgentData.getHighEntropyValues(['bitness'])\
                   .then(function (v) { hints = v.bitness + ':' + v.mobile; });",
            )
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        crate::run_window_timers(&window).unwrap();
        crate::run_window_microtasks(&window).unwrap();
        assert_eq!(
            realm.evaluate_script(
                "[idle, hints, navigator.userAgentData.brands.length > 0, navigator.onLine].join()"
            ),
            Ok(Value::String("false:true,64:false,true,true".into()))
        );
    }
}
