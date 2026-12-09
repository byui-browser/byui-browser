//! `AbortController`, `AbortSignal`, and the `DOMException` interface.
//!
//! An `AbortSignal` is an event target with `aborted`, `reason`, `onabort`,
//! and `throwIfAborted()`. `AbortController.prototype.abort(reason)` aborts
//! its signal once: it records the reason (an `AbortError` `DOMException` by
//! default) and fires `abort`. The static `AbortSignal.abort()`,
//! `AbortSignal.timeout(ms)` (using the Window's timers), and
//! `AbortSignal.any(signals)` are supported.
//!
//! Limitation: `fetch()` and `XMLHttpRequest` only consult `aborted` before
//! a request starts; aborting cannot interrupt one already running.

use std::sync::{Arc, Mutex};

use js::{Function, JsError, JsResult, Object, Realm, Value};

use crate::event::EventTargetRef;
use crate::interfaces;

/// Per-signal state shared by its methods and its controller.
struct SignalState {
    object: js::WeakObject,
    target: EventTargetRef,
    network_controller: net::AbortController,
    /// Signals created by `AbortSignal.any()` that follow this one.
    dependents: Mutex<Vec<(js::WeakObject, Arc<SignalState>)>>,
}

/// Creates a `DOMException`-like error object named `name`.
pub(crate) fn dom_exception(name: &str, message: &str) -> Value {
    let prototype = dom_exception_prototype();
    let error = Object::with_prototype(Some(prototype));
    error.set("name", Value::String(name.into()));
    error.set("message", Value::String(message.into()));
    error.set("code", Value::Number(legacy_code(name)));
    Value::Object(error)
}

/// The legacy numeric `code` of a `DOMException` name.
fn legacy_code(name: &str) -> f64 {
    match name {
        "IndexSizeError" => 1.0,
        "HierarchyRequestError" => 3.0,
        "WrongDocumentError" => 4.0,
        "InvalidCharacterError" => 5.0,
        "NoModificationAllowedError" => 7.0,
        "NotFoundError" => 8.0,
        "NotSupportedError" => 9.0,
        "InvalidStateError" => 11.0,
        "SyntaxError" => 12.0,
        "InvalidModificationError" => 13.0,
        "NamespaceError" => 14.0,
        "InvalidAccessError" => 15.0,
        "SecurityError" => 18.0,
        "NetworkError" => 19.0,
        "AbortError" => 20.0,
        "QuotaExceededError" => 22.0,
        "TimeoutError" => 23.0,
        "DataCloneError" => 25.0,
        _ => 0.0,
    }
}

/// `DOMException.prototype`, shared by every realm and inheriting from
/// `Error.prototype`.
fn dom_exception_prototype() -> Object {
    static PROTOTYPE: std::sync::OnceLock<(Function, Object)> = std::sync::OnceLock::new();
    PROTOTYPE
        .get_or_init(|| {
            let prototype = Object::with_prototype(Some(js::runtime::error_prototype("Error")));
            let constructor = Function::from_host_constructor(
                "DOMException",
                Arc::new(|_| {
                    Err(JsError::thrown(interfaces::type_error(
                        "Failed to construct 'DOMException': Please use the 'new' operator",
                    )))
                }),
                Arc::new(|arguments| {
                    let message = match arguments.first() {
                        None | Some(Value::Undefined) => String::new(),
                        Some(value) => value.to_string(),
                    };
                    let name = match arguments.get(1) {
                        None | Some(Value::Undefined) => "Error".to_owned(),
                        Some(value) => value.to_string(),
                    };
                    Ok(dom_exception(&name, &message))
                }),
            );
            interfaces::attach(&constructor, &prototype);
            (constructor, prototype)
        })
        .1
        .clone()
}

fn dom_exception_constructor() -> Function {
    let prototype = dom_exception_prototype();
    match prototype.get_own("constructor") {
        Some(Value::Function(constructor)) => constructor,
        _ => unreachable!("DOMException.prototype.constructor is set at creation"),
    }
}

/// Aborts the signal behind `state` with `reason`, unless already aborted.
fn abort(state: &Arc<SignalState>, reason: Value) {
    let Some(object) = state.object.upgrade() else {
        return;
    };
    if matches!(object.get("aborted"), Some(Value::Boolean(true))) {
        return;
    }
    object.set("aborted", Value::Boolean(true));
    object.set("reason", reason.clone());
    state.network_controller.abort();
    let dependents = std::mem::take(&mut *state.dependents.lock().unwrap());
    interfaces::fire_simple_event(&state.target, &object, "abort");
    for (_, dependent) in dependents {
        abort(&dependent, reason.clone());
    }
}

fn abort_reason(reason: Option<&Value>) -> Value {
    match reason {
        None | Some(Value::Undefined) => {
            dom_exception("AbortError", "signal is aborted without reason")
        }
        Some(reason) => reason.clone(),
    }
}

/// The realm's signal and controller prototypes and timer access.
#[derive(Clone)]
struct Abort {
    signal_prototype: Object,
    controller_prototype: Object,
    evaluator: js::ScriptEvaluator,
    set_timeout: Option<Function>,
}

impl Abort {
    fn new_signal(&self) -> (Object, Arc<SignalState>) {
        let (object, target) =
            interfaces::host_event_target(Some(self.evaluator.clone()), &["abort"], "AbortSignal");
        object.set("aborted", Value::Boolean(false));
        object.set("reason", Value::Undefined);
        let state = Arc::new(SignalState {
            object: object.downgrade(),
            target,
            network_controller: net::AbortController::new(),
            dependents: Mutex::new(Vec::new()),
        });
        object.set_internal(Arc::clone(&state));
        interfaces::adopt(&object, &self.signal_prototype);
        (object, state)
    }
}

fn signal_state(value: &Value) -> Option<Arc<SignalState>> {
    match value {
        Value::Object(object) => object.internal::<SignalState>(),
        _ => None,
    }
}

/// Returns the network cancellation signal represented by a JavaScript
/// `AbortSignal`, when `value` is one of this binding's signals.
pub(crate) fn network_signal(value: &Value) -> Option<net::AbortSignal> {
    signal_state(value).map(|state| state.network_controller.signal())
}

/// Registers `AbortController`, `AbortSignal`, and `DOMException`.
pub(crate) fn register(realm: &mut Realm) -> JsResult<()> {
    let event_target = crate::node::event_target_prototype(realm)?;
    let signal_prototype = Object::with_prototype(Some(event_target));
    let controller_prototype = Object::new();
    let set_timeout = match realm.registered_global_value("setTimeout") {
        Some(Value::Function(function)) => Some(function),
        _ => None,
    };
    let abort_state = Abort {
        signal_prototype: signal_prototype.clone(),
        controller_prototype: controller_prototype.clone(),
        evaluator: realm.script_evaluator(),
        set_timeout,
    };

    signal_prototype.set_method(
        "throwIfAborted",
        Arc::new(|_| {
            if let Value::Object(signal) = js::runtime::host_this()
                && matches!(signal.get("aborted"), Some(Value::Boolean(true)))
            {
                return Err(JsError::thrown(
                    signal.get("reason").unwrap_or(Value::Undefined),
                ));
            }
            Ok(Value::Undefined)
        }),
    );
    let signal_constructor = Function::from_host_constructor(
        "AbortSignal",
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
    interfaces::attach(&signal_constructor, &signal_prototype);
    let for_abort = abort_state.clone();
    signal_constructor.set_own_property(
        "abort",
        Value::Function(Function::from_host(
            "abort",
            Arc::new(move |arguments| {
                let (object, state) = for_abort.new_signal();
                abort(&state, abort_reason(arguments.first()));
                Ok(Value::Object(object))
            }),
        )),
    );
    let for_timeout = abort_state.clone();
    signal_constructor.set_own_property(
        "timeout",
        Value::Function(Function::from_host(
            "timeout",
            Arc::new(move |arguments| {
                let delay = match arguments.first() {
                    Some(Value::Number(delay)) if delay.is_finite() && *delay >= 0.0 => *delay,
                    _ => {
                        return Err(JsError::thrown(interfaces::type_error(
                            "AbortSignal.timeout() requires a non-negative delay",
                        )));
                    }
                };
                let (object, state) = for_timeout.new_signal();
                if let Some(set_timeout) = &for_timeout.set_timeout {
                    let callback = Function::from_host(
                        "abortSignalTimeout",
                        Arc::new(move |_| {
                            abort(&state, dom_exception("TimeoutError", "signal timed out"));
                            Ok(Value::Undefined)
                        }),
                    );
                    set_timeout.call(&[Value::Function(callback), Value::Number(delay)])?;
                }
                Ok(Value::Object(object))
            }),
        )),
    );
    let for_any = abort_state.clone();
    signal_constructor.set_own_property(
        "any",
        Value::Function(Function::from_host(
            "any",
            Arc::new(move |arguments| {
                let (object, state) = for_any.new_signal();
                let sources = match arguments.first() {
                    Some(Value::Array(list) | Value::Object(list)) => {
                        let length = match list.get("length") {
                            Some(Value::Number(length)) => length as usize,
                            _ => 0,
                        };
                        (0..length)
                            .filter_map(|index| list.get(&index.to_string()))
                            .collect::<Vec<_>>()
                    }
                    _ => Vec::new(),
                };
                for source in sources {
                    let Some(source_state) = signal_state(&source) else {
                        continue;
                    };
                    let Value::Object(source_object) = &source else {
                        continue;
                    };
                    if matches!(source_object.get("aborted"), Some(Value::Boolean(true))) {
                        abort(
                            &state,
                            source_object.get("reason").unwrap_or(Value::Undefined),
                        );
                        break;
                    }
                    source_state
                        .dependents
                        .lock()
                        .unwrap()
                        .push((object.downgrade(), Arc::clone(&state)));
                }
                Ok(Value::Object(object))
            }),
        )),
    );

    controller_prototype.set_method(
        "abort",
        Arc::new(|arguments| {
            if let Value::Object(controller) = js::runtime::host_this()
                && let Some(signal) = controller.get("signal")
                && let Some(state) = signal_state(&signal)
            {
                abort(&state, abort_reason(arguments.first()));
            }
            Ok(Value::Undefined)
        }),
    );
    let for_controller = abort_state.clone();
    let controller_constructor = Function::from_host_constructor(
        "AbortController",
        Arc::new(|_| {
            Err(JsError::thrown(interfaces::type_error(
                "Failed to construct 'AbortController': Please use the 'new' operator",
            )))
        }),
        Arc::new(move |_| {
            let controller =
                Object::with_prototype(Some(for_controller.controller_prototype.clone()));
            let (signal, _) = for_controller.new_signal();
            controller.set_read_only("signal", Value::Object(signal));
            Ok(Value::Object(controller))
        }),
    );
    interfaces::attach(&controller_constructor, &controller_prototype);
    interfaces::expose(realm, "AbortSignal", Value::Function(signal_constructor))?;
    interfaces::expose(
        realm,
        "AbortController",
        Value::Function(controller_constructor),
    )?;
    interfaces::expose(
        realm,
        "DOMException",
        Value::Function(dom_exception_constructor()),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use js::{Realm, Value};

    fn realm() -> Realm {
        let mut realm = Realm::new();
        crate::register_window_with_url(&mut realm, "https://example.test/").unwrap();
        super::register(&mut realm).unwrap();
        realm
    }

    #[test]
    fn controller_aborts_its_signal_once() {
        let realm = realm();
        assert_eq!(
            realm.evaluate_script(
                "var c = new AbortController(); var log = [];\
                 c.signal.addEventListener('abort', function (e) { log.push(e.type); });\
                 c.signal.onabort = function () { log.push('on'); };\
                 c.abort(); c.abort();\
                 var thrown; try { c.signal.throwIfAborted(); } catch (e) { thrown = e.name; }\
                 [log.join('+'), c.signal.aborted, c.signal.reason.name, thrown,\
                  c.signal instanceof AbortSignal, c.signal instanceof EventTarget,\
                  c.signal.reason instanceof DOMException, c.signal.reason instanceof Error].join()"
            ),
            Ok(Value::String(
                "abort+on,true,AbortError,AbortError,true,true,true,true".into()
            ))
        );
    }

    #[test]
    fn static_signals_abort_and_follow_sources() {
        let realm = realm();
        assert_eq!(
            realm.evaluate_script(
                "var a = AbortSignal.abort('why'); var c = new AbortController();\
                 var any = AbortSignal.any([c.signal]); c.abort('later');\
                 var t = AbortSignal.timeout(5);\
                 [a.aborted, a.reason, any.aborted, any.reason, t.aborted,\
                  new DOMException('m', 'NotFoundError').code].join()"
            ),
            Ok(Value::String("true,why,true,later,false,8".into()))
        );
    }
}
