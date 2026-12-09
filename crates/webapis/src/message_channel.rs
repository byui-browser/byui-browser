//! `MessageChannel`, `MessagePort`, and `BroadcastChannel`.
//!
//! A `MessageChannel` holds two entangled [`MessagePort`] objects. Calling
//! `postMessage(data)` on one port queues a `message` event on the other. The
//! event is delivered as its own task through the Window's `setTimeout()`
//! timer queue, never synchronously and never inside the posting call, so it
//! runs after the current script and its microtask checkpoint. Messages on
//! one port are delivered in the order they were posted. Pages (Google's
//! scheduler among them) use this as a fast `setImmediate()`.
//!
//! Port start semantics follow HTML: messages stay queued until the port is
//! started, which `start()` or assigning a function to `onmessage` does.
//! Listeners added only with `addEventListener('message', ...)` receive
//! nothing until `start()` is called.
//!
//! `BroadcastChannel(name)` delivers to every other open `BroadcastChannel`
//! with the same name in the same realm, asynchronously and never to the
//! posting object itself.
//!
//! Limitations:
//! - Payloads are copied with the engine's `structuredClone()` algorithm,
//!   which deep-copies plain values, objects, and arrays (including cycles)
//!   and rejects functions with a `DataCloneError`. Typed built-ins such as
//!   `Date`, `Map`, `Set`, or `ArrayBuffer` are copied as plain objects.
//! - Transferring ports or buffers through `postMessage(data, transfer)` is
//!   not supported: the transfer list is ignored and `event.ports` is
//!   always empty.
//! - `BroadcastChannel` delivery is limited to the current realm. There is
//!   no cross-tab, cross-frame, or cross-process delivery.
//! - `MessageEvent` instances from ports have an empty `origin` and `null`
//!   `source`; broadcast events carry the realm's origin.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use js::{Function, JsError, JsResult, Object, Realm, Value, WeakObject};

use crate::event::{EventTargetRef, dispatch_event_target, event_object};
use crate::event_handler::HandlerContext;
use crate::interfaces;

/// Realm-wide state shared by every port and broadcast channel.
#[derive(Clone)]
struct Env {
    /// The Window's `setTimeout`, used to queue one task per message.
    set_timeout: Option<Function>,
    evaluator: js::ScriptEvaluator,
    port_prototype: Object,
    broadcast_prototype: Object,
    window: Option<Object>,
    broadcasts: Arc<Mutex<HashMap<String, Vec<Weak<ChannelState>>>>>,
}

impl Env {
    /// Queues `task` to run as a separate timer task.
    fn queue_task(&self, task: impl Fn() + Send + Sync + 'static) {
        let Some(set_timeout) = &self.set_timeout else {
            log::warn!("message delivery needs window.setTimeout, which is not registered");
            return;
        };
        let callback = Function::from_host(
            "messageTask",
            Arc::new(move |_| {
                task();
                Ok(Value::Undefined)
            }),
        );
        if let Err(error) = set_timeout.call(&[Value::Function(callback), Value::Number(0.0)]) {
            log::warn!("failed to queue message task: {error}");
        }
    }

    fn origin(&self) -> String {
        match self
            .window
            .as_ref()
            .and_then(|w| w.get("__postMessageOrigin"))
        {
            Some(Value::String(origin)) => origin,
            _ => String::new(),
        }
    }
}

/// The receiving half shared by ports and broadcast channels.
struct ChannelState {
    object: WeakObject,
    target: EventTargetRef,
    queue: Mutex<VecDeque<Value>>,
    started: Mutex<bool>,
    closed: Mutex<bool>,
    /// The entangled port; unused by broadcast channels.
    peer: Mutex<Option<Weak<ChannelState>>>,
    /// Broadcast channel name, or `None` for a port.
    name: Option<String>,
}

fn flag(value: &Mutex<bool>) -> bool {
    *value.lock().unwrap_or_else(PoisonError::into_inner)
}

fn set_flag(value: &Mutex<bool>) {
    *value.lock().unwrap_or_else(PoisonError::into_inner) = true;
}

impl ChannelState {
    /// Delivers the oldest queued message, when the channel can receive.
    fn deliver_one(&self, env: &Env) {
        if flag(&self.closed) || (self.name.is_none() && !flag(&self.started)) {
            return;
        }
        let Some(data) = self
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
        else {
            return;
        };
        let Some(object) = self.object.upgrade() else {
            return;
        };
        let event = event_object("message".into(), false, false);
        crate::event_interfaces::set_interface(&event, "MessageEvent");
        event.set("data", data);
        let origin = if self.name.is_some() {
            env.origin()
        } else {
            String::new()
        };
        event.set("origin", Value::String(origin));
        event.set("lastEventId", Value::String(String::new()));
        event.set("source", Value::Null);
        event.set("ports", interfaces::array(Vec::new()));
        if let Err(error) = dispatch_event_target(&self.target, &object, &[Value::Object(event)]) {
            log::warn!("message event dispatch failed: {error}");
        }
    }

    /// Queues `data` and schedules its delivery task.
    fn enqueue(self: &Arc<Self>, env: &Env, data: Value) {
        if flag(&self.closed) {
            return;
        }
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(data);
        if self.name.is_some() || flag(&self.started) {
            self.schedule(env);
        }
    }

    fn schedule(self: &Arc<Self>, env: &Env) {
        let state = Arc::clone(self);
        let task_env = env.clone();
        env.queue_task(move || state.deliver_one(&task_env));
    }

    fn start(self: &Arc<Self>, env: &Env) {
        if flag(&self.started) {
            return;
        }
        set_flag(&self.started);
        let pending = self
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        for _ in 0..pending {
            self.schedule(env);
        }
    }

    fn close(&self) {
        set_flag(&self.closed);
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        *self.peer.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

fn illegal_constructor() -> JsError {
    JsError::thrown(interfaces::type_error("Illegal constructor"))
}

fn new_state(
    env: &Env,
    handlers: &[&str],
    interface: &'static str,
    name: Option<String>,
) -> (Object, Arc<ChannelState>, HandlerContext) {
    let (object, target) =
        interfaces::host_event_target(Some(env.evaluator.clone()), handlers, interface);
    let context = HandlerContext::new(Arc::clone(&target), Some(env.evaluator.clone()));
    let state = Arc::new(ChannelState {
        object: object.downgrade(),
        target,
        queue: Mutex::new(VecDeque::new()),
        started: Mutex::new(false),
        closed: Mutex::new(false),
        peer: Mutex::new(None),
        name,
    });
    object.set_internal(Arc::clone(&state));
    (object, state, context)
}

/// Builds one `MessagePort`; `peer` is wired up by the caller.
fn new_port(env: &Env) -> (Object, Arc<ChannelState>) {
    let (object, state, context) =
        new_state(env, &["message", "messageerror"], "MessagePort", None);
    // Assigning a function to `onmessage` implicitly starts the port.
    let getter_context = context.clone();
    let setter_state = Arc::clone(&state);
    let setter_env = env.clone();
    object.define_accessor(
        "onmessage",
        Arc::new(move || Ok(getter_context.get("message"))),
        Some(Arc::new(move |value| {
            let is_handler = matches!(value, Value::Function(_) | Value::Object(_));
            context.set("message", value);
            if is_handler {
                setter_state.start(&setter_env);
            }
            Ok(())
        })),
    );

    let post_state = Arc::clone(&state);
    let post_env = env.clone();
    object.set_method(
        "postMessage",
        Arc::new(move |arguments| {
            let data = crate::window::structured_clone(
                arguments.first().unwrap_or(&Value::Undefined),
                None,
            )?;
            let peer = post_state
                .peer
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
                .and_then(Weak::upgrade);
            if let Some(peer) = peer
                && !flag(&post_state.closed)
            {
                peer.enqueue(&post_env, data);
            }
            Ok(Value::Undefined)
        }),
    );
    let start_state = Arc::clone(&state);
    let start_env = env.clone();
    object.set_method(
        "start",
        Arc::new(move |_| {
            start_state.start(&start_env);
            Ok(Value::Undefined)
        }),
    );
    let close_state = Arc::clone(&state);
    object.set_method(
        "close",
        Arc::new(move |_| {
            let peer = close_state
                .peer
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
                .and_then(Weak::upgrade);
            close_state.close();
            if let Some(peer) = peer {
                *peer.peer.lock().unwrap_or_else(PoisonError::into_inner) = None;
            }
            Ok(Value::Undefined)
        }),
    );
    interfaces::adopt(&object, &env.port_prototype);
    (object, state)
}

fn new_broadcast(env: &Env, name: String) -> Object {
    let (object, state, _) = new_state(
        env,
        &["message", "messageerror"],
        "BroadcastChannel",
        Some(name.clone()),
    );
    object.set_read_only("name", Value::String(name.clone()));
    env.broadcasts
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(name)
        .or_default()
        .push(Arc::downgrade(&state));

    let post_state = Arc::clone(&state);
    let post_env = env.clone();
    object.set_method(
        "postMessage",
        Arc::new(move |arguments| {
            if flag(&post_state.closed) {
                return Err(JsError::thrown(crate::abort::dom_exception(
                    "InvalidStateError",
                    "BroadcastChannel is closed",
                )));
            }
            let value = arguments.first().unwrap_or(&Value::Undefined);
            let Some(name) = &post_state.name else {
                return Ok(Value::Undefined);
            };
            // Clone once up front so a DataCloneError throws synchronously.
            crate::window::structured_clone(value, None)?;
            let peers: Vec<Arc<ChannelState>> = post_env
                .broadcasts
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(name)
                .map(|list| list.iter().filter_map(Weak::upgrade).collect())
                .unwrap_or_default();
            for peer in peers {
                if Arc::ptr_eq(&peer, &post_state) {
                    continue;
                }
                peer.enqueue(&post_env, crate::window::structured_clone(value, None)?);
            }
            Ok(Value::Undefined)
        }),
    );
    let close_state = Arc::clone(&state);
    let close_env = env.clone();
    object.set_method(
        "close",
        Arc::new(move |_| {
            close_state.close();
            if let Some(name) = &close_state.name
                && let Some(list) = close_env
                    .broadcasts
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get_mut(name)
            {
                list.retain(|other| {
                    other
                        .upgrade()
                        .is_some_and(|other| !Arc::ptr_eq(&other, &close_state))
                });
            }
            Ok(Value::Undefined)
        }),
    );
    interfaces::adopt(&object, &env.broadcast_prototype);
    object
}

/// Registers `MessageChannel`, `MessagePort`, and `BroadcastChannel` on
/// `realm`.
///
/// Call after the Window (and its `setTimeout`) is registered. Delivery runs
/// as timer tasks, so pages must pump the Window's timers
/// ([`crate::run_window_timers`]) for messages to arrive.
pub(crate) fn register(realm: &mut Realm) -> JsResult<()> {
    let event_target = crate::node::event_target_prototype(realm)?;
    let set_timeout = match realm.registered_global_value("setTimeout") {
        Some(Value::Function(function)) => Some(function),
        _ => None,
    };
    let window = match realm.registered_global_value("window") {
        Some(Value::Object(window)) => Some(window),
        _ => None,
    };
    let env = Env {
        set_timeout,
        evaluator: realm.script_evaluator(),
        port_prototype: Object::with_prototype(Some(event_target.clone())),
        broadcast_prototype: Object::with_prototype(Some(event_target)),
        window,
        broadcasts: Arc::default(),
    };

    let port_constructor = Function::from_host_constructor(
        "MessagePort",
        Arc::new(|_| Err(illegal_constructor())),
        Arc::new(|_| Err(illegal_constructor())),
    );
    interfaces::attach(&port_constructor, &env.port_prototype);
    interfaces::declare_methods(&env.port_prototype, &["postMessage", "start", "close"]);

    let channel_prototype = Object::new();
    let channel_prototype_for_attach = channel_prototype.clone();
    let channel_env = env.clone();
    let channel_constructor = Function::from_host_constructor(
        "MessageChannel",
        Arc::new(|_| {
            Err(JsError::thrown(interfaces::type_error(
                "Failed to construct 'MessageChannel': Please use the 'new' operator",
            )))
        }),
        Arc::new(move |_| {
            let (port1, state1) = new_port(&channel_env);
            let (port2, state2) = new_port(&channel_env);
            *state1.peer.lock().unwrap_or_else(PoisonError::into_inner) =
                Some(Arc::downgrade(&state2));
            *state2.peer.lock().unwrap_or_else(PoisonError::into_inner) =
                Some(Arc::downgrade(&state1));
            let channel = Object::with_prototype(Some(channel_prototype.clone()));
            channel.set_read_only("port1", Value::Object(port1));
            channel.set_read_only("port2", Value::Object(port2));
            Ok(Value::Object(channel))
        }),
    );
    interfaces::attach(&channel_constructor, &channel_prototype_for_attach);

    interfaces::declare_methods(&env.broadcast_prototype, &["postMessage", "close"]);
    let broadcast_env = env.clone();
    let broadcast_constructor = Function::from_host_constructor(
        "BroadcastChannel",
        Arc::new(|_| {
            Err(JsError::thrown(interfaces::type_error(
                "Failed to construct 'BroadcastChannel': Please use the 'new' operator",
            )))
        }),
        Arc::new(move |arguments| {
            let Some(name) = arguments.first() else {
                return Err(JsError::thrown(interfaces::type_error(
                    "Failed to construct 'BroadcastChannel': 1 argument required, but only 0 present.",
                )));
            };
            Ok(Value::Object(new_broadcast(
                &broadcast_env,
                name.to_string(),
            )))
        }),
    );
    interfaces::attach(&broadcast_constructor, &env.broadcast_prototype);

    interfaces::expose(realm, "MessagePort", Value::Function(port_constructor))?;
    interfaces::expose(
        realm,
        "MessageChannel",
        Value::Function(channel_constructor),
    )?;
    interfaces::expose(
        realm,
        "BroadcastChannel",
        Value::Function(broadcast_constructor),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use js::{Realm, Value};

    fn realm() -> (Realm, js::Object) {
        let mut realm = Realm::new();
        let window = crate::register_window_with_url(&mut realm, "https://example.test/").unwrap();
        super::register(&mut realm).unwrap();
        (realm, window)
    }

    fn pump(window: &js::Object) {
        for _ in 0..4 {
            std::thread::sleep(std::time::Duration::from_millis(6));
            crate::run_window_timers(window).unwrap();
            crate::run_window_microtasks(window).unwrap();
        }
    }

    fn eval(realm: &Realm, source: &str) -> Value {
        realm.evaluate_script(source).unwrap()
    }

    #[test]
    fn port_delivery_is_asynchronous_and_ordered() {
        let (realm, window) = realm();
        eval(
            &realm,
            "var log = []; var c = new MessageChannel();\
             c.port1.onmessage = function (e) { log.push('m' + e.data.n); };\
             c.port2.postMessage({ n: 1 }); c.port2.postMessage({ n: 2 });\
             Promise.resolve().then(function () { log.push('micro'); });\
             setTimeout(function () { log.push('t'); }, 0);\
             log.push('sync');",
        );
        assert_eq!(eval(&realm, "log.join()"), Value::String("sync".into()));
        // The script's own microtask checkpoint runs before any message task.
        crate::run_window_microtasks(&window).unwrap();
        pump(&window);
        assert_eq!(
            eval(&realm, "log.join()"),
            Value::String("sync,micro,m1,m2,t".into())
        );
    }

    #[test]
    fn message_data_is_cloned_and_event_shape() {
        let (realm, window) = realm();
        eval(
            &realm,
            "var got; var src = { a: [1, 2] }; var c = new MessageChannel();\
             c.port2.onmessage = function (e) { got = e; };\
             c.port1.postMessage(src); src.a.push(3);",
        );
        pump(&window);
        assert_eq!(
            eval(
                &realm,
                "[got.data.a.length, got instanceof MessageEvent, got.type, got.origin === '',\
                 got.target === c.port2, c.port1 instanceof MessagePort,\
                 c.port1 instanceof EventTarget].join()"
            ),
            Value::String("2,true,message,true,true,true,true".into())
        );
        assert!(
            realm
                .evaluate_script("c.port1.postMessage(function () {})")
                .is_err()
        );
    }

    #[test]
    fn add_event_listener_needs_start_and_close_stops_delivery() {
        let (realm, window) = realm();
        eval(
            &realm,
            "var log = []; var c = new MessageChannel();\
             c.port1.addEventListener('message', function (e) { log.push(e.data); });\
             c.port2.postMessage('a');",
        );
        pump(&window);
        assert_eq!(eval(&realm, "log.length"), Value::Number(0.0));
        eval(&realm, "c.port1.start(); c.port2.postMessage('b');");
        pump(&window);
        assert_eq!(eval(&realm, "log.join()"), Value::String("a,b".into()));
        eval(
            &realm,
            "c.port2.close(); c.port2.postMessage('c'); c.port1.postMessage('d');",
        );
        pump(&window);
        assert_eq!(eval(&realm, "log.join()"), Value::String("a,b".into()));
    }

    #[test]
    fn broadcast_channel_reaches_peers_but_not_itself() {
        let (realm, window) = realm();
        eval(
            &realm,
            "var log = []; var a = new BroadcastChannel('x');\
             var b = new BroadcastChannel('x'); var o = new BroadcastChannel('y');\
             var d = new BroadcastChannel('x');\
             a.onmessage = function (e) { log.push('a'); };\
             b.onmessage = function (e) { log.push('b:' + e.data + ':' + e.origin); };\
             o.onmessage = function () { log.push('o'); };\
             d.onmessage = function () { log.push('d'); }; d.close();\
             a.postMessage('hi'); log.push('sync');",
        );
        assert_eq!(eval(&realm, "log.join()"), Value::String("sync".into()));
        pump(&window);
        assert_eq!(
            eval(&realm, "[log.join(), a.name].join('|')"),
            Value::String("sync,b:hi:https://example.test|x".into())
        );
        assert!(realm.evaluate_script("d.postMessage(1)").is_err());
    }

    #[test]
    fn window_post_message_delivers_asynchronously_with_origin() {
        let (realm, window) = realm();
        eval(
            &realm,
            "var got; addEventListener('message', function (e) { got = e; });\
             postMessage({ k: 1 }, '*');",
        );
        assert_eq!(eval(&realm, "got === undefined"), Value::Boolean(true));
        crate::run_window_messages(&window).unwrap();
        assert_eq!(
            eval(
                &realm,
                "[got.data.k, got.origin, got.source === window, got instanceof MessageEvent].join()"
            ),
            Value::String("1,https://example.test,true,true".into())
        );
    }
}
