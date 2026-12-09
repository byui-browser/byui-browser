//! Interface objects for `Event` and its subclasses.
//!
//! Every event object, whether constructed by a script (`new MouseEvent(...)`)
//! or by the browser for dispatch, inherits from one of these prototypes, so
//! `event instanceof KeyboardEvent`, `Event.prototype.preventDefault`, and
//! patched prototype methods work. The `Event` methods live on
//! `Event.prototype` and act on their receiver; events carry their state in
//! own properties (`cancelable`, `defaultPrevented`, ...), as before.
//!
//! Limitation: the interface objects are shared by every realm in the
//! process, like the engine's own built-ins (`Array.prototype`, ...), so a
//! page that patches `Event.prototype` affects other pages in the same
//! process.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use js::{Function, HostFunction, JsResult, Object, Realm, Value};

use crate::event_constructors as constructors;

/// `(interface, parent, constructor)`. A `None` constructor builds a plain
/// event with the base members only.
type Entry = (
    &'static str,
    Option<&'static str>,
    Option<fn(&[Value]) -> JsResult<Value>>,
);

const INTERFACES: &[Entry] = &[
    ("Event", None, Some(constructors::plain_event_constructor)),
    (
        "CustomEvent",
        Some("Event"),
        Some(crate::event::custom_event_constructor),
    ),
    (
        "UIEvent",
        Some("Event"),
        Some(constructors::ui_event_constructor),
    ),
    (
        "FocusEvent",
        Some("UIEvent"),
        Some(constructors::focus_event_constructor),
    ),
    (
        "MouseEvent",
        Some("UIEvent"),
        Some(constructors::mouse_event_constructor),
    ),
    (
        "PointerEvent",
        Some("MouseEvent"),
        Some(constructors::pointer_event_constructor),
    ),
    (
        "WheelEvent",
        Some("MouseEvent"),
        Some(constructors::mouse_event_constructor),
    ),
    (
        "DragEvent",
        Some("MouseEvent"),
        Some(constructors::mouse_event_constructor),
    ),
    (
        "KeyboardEvent",
        Some("UIEvent"),
        Some(constructors::keyboard_event_constructor),
    ),
    (
        "InputEvent",
        Some("UIEvent"),
        Some(crate::event::input_event_constructor),
    ),
    (
        "CompositionEvent",
        Some("UIEvent"),
        Some(constructors::ui_event_constructor),
    ),
    (
        "TouchEvent",
        Some("UIEvent"),
        Some(constructors::ui_event_constructor),
    ),
    (
        "HashChangeEvent",
        Some("Event"),
        Some(crate::event::hashchange_event_constructor),
    ),
    ("ErrorEvent", Some("Event"), None),
    ("MessageEvent", Some("Event"), None),
    ("ProgressEvent", Some("Event"), None),
    ("PopStateEvent", Some("Event"), None),
    ("PageTransitionEvent", Some("Event"), None),
    ("PromiseRejectionEvent", Some("Event"), None),
    ("AnimationEvent", Some("Event"), None),
    ("TransitionEvent", Some("Event"), None),
    ("SubmitEvent", Some("Event"), Some(submit_event_constructor)),
    ("StorageEvent", Some("Event"), None),
    ("BeforeUnloadEvent", Some("Event"), None),
    ("CloseEvent", Some("Event"), None),
    ("SecurityPolicyViolationEvent", Some("Event"), None),
];

fn submit_event_constructor(arguments: &[Value]) -> JsResult<Value> {
    let Value::Object(event) = constructors::plain_event_constructor(arguments)? else {
        unreachable!("Event construction returns an object");
    };
    let submitter = match arguments.get(1) {
        Some(Value::Object(options) | Value::Array(options)) => {
            options.get_property("submitter")?
        }
        _ => None,
    };
    let submitter = match submitter {
        None | Some(Value::Null | Value::Undefined) => Value::Null,
        Some(value) => {
            let (document, node) = crate::node::node_of(&value).map_err(|_| {
                js::JsError::thrown(crate::interfaces::type_error("Expected an Element"))
            })?;
            if document.lock().unwrap().element_snapshot(node).is_none() {
                return Err(js::JsError::thrown(crate::interfaces::type_error(
                    "Expected an Element",
                )));
            }
            value
        }
    };
    event.set_read_only("submitter", submitter);
    Ok(Value::Object(event))
}

/// The phase constants shared by `Event` and `Event.prototype`.
const PHASES: [(&str, f64); 4] = [
    ("NONE", 0.0),
    ("CAPTURING_PHASE", 1.0),
    ("AT_TARGET", 2.0),
    ("BUBBLING_PHASE", 3.0),
];

struct EventInterfaces {
    interfaces: HashMap<&'static str, (Function, Object)>,
}

fn interfaces() -> &'static EventInterfaces {
    static INTERFACES_CELL: OnceLock<EventInterfaces> = OnceLock::new();
    INTERFACES_CELL.get_or_init(build)
}

fn flag(event: &Object, name: &str) -> bool {
    matches!(event.get(name), Some(Value::Boolean(true)))
}

fn receiver() -> Option<Object> {
    match js::runtime::host_this() {
        Value::Object(object) => Some(object),
        _ => None,
    }
}

fn install_event_methods(prototype: &Object) {
    prototype.set_method(
        "preventDefault",
        Arc::new(|_| {
            if let Some(event) = receiver()
                && flag(&event, "cancelable")
                && !flag(&event, "__passiveListener")
            {
                event.set("defaultPrevented", Value::Boolean(true));
                event.set("returnValue", Value::Boolean(false));
            }
            Ok(Value::Undefined)
        }),
    );
    prototype.set_method(
        "stopPropagation",
        Arc::new(|_| {
            if let Some(event) = receiver() {
                event.set("__stopPropagation", Value::Boolean(true));
                event.set("cancelBubble", Value::Boolean(true));
            }
            Ok(Value::Undefined)
        }),
    );
    prototype.set_method(
        "stopImmediatePropagation",
        Arc::new(|_| {
            if let Some(event) = receiver() {
                event.set("__stopPropagation", Value::Boolean(true));
                event.set("__stopImmediatePropagation", Value::Boolean(true));
                event.set("cancelBubble", Value::Boolean(true));
            }
            Ok(Value::Undefined)
        }),
    );
    // While dispatching, the path recorded by the DOM dispatcher (target and
    // its ancestors up to the document) or else the current target alone;
    // empty once dispatch has finished, as the DOM Standard requires.
    // Limitation: the Window is not part of the recorded path.
    prototype.set_method(
        "composedPath",
        Arc::new(|_| {
            let Some(event) = receiver() else {
                return Ok(crate::interfaces::array(Vec::new()));
            };
            if !flag(&event, "__dispatchFlag") {
                return Ok(crate::interfaces::array(Vec::new()));
            }
            if let Some(path @ Value::Array(_)) = event.get("__composedPath") {
                return Ok(path);
            }
            let mut path = Vec::new();
            if let Some(target @ (Value::Object(_) | Value::Function(_))) =
                event.get("currentTarget")
            {
                path.push(target);
            }
            Ok(crate::interfaces::array(path))
        }),
    );
    prototype.set_method(
        "initEvent",
        Arc::new(|arguments| {
            if let Some(event) = receiver()
                && !flag(&event, "__dispatchFlag")
            {
                let event_type = arguments.first().map(Value::to_string).unwrap_or_default();
                event.set("type", Value::String(event_type));
                event.set(
                    "bubbles",
                    Value::Boolean(arguments.get(1).is_some_and(crate::interfaces::truthy)),
                );
                event.set(
                    "cancelable",
                    Value::Boolean(arguments.get(2).is_some_and(crate::interfaces::truthy)),
                );
                event.set("defaultPrevented", Value::Boolean(false));
            }
            Ok(Value::Undefined)
        }),
    );
    for (name, value) in PHASES {
        prototype.set_read_only(name, Value::Number(value));
    }
}

/// `getModifierState()` for mouse and keyboard events, from the event's own
/// modifier flags.
fn install_modifier_state(prototype: &Object) {
    prototype.set_method(
        "getModifierState",
        Arc::new(|arguments| {
            let Some(event) = receiver() else {
                return Ok(Value::Boolean(false));
            };
            let key = arguments.first().map_or_else(String::new, Value::to_string);
            let member = match key.as_str() {
                "Control" => "ctrlKey",
                "Shift" => "shiftKey",
                "Alt" => "altKey",
                "Meta" => "metaKey",
                _ => return Ok(Value::Boolean(false)),
            };
            Ok(Value::Boolean(flag(&event, member)))
        }),
    );
}

/// Sets the base `Event` fields shared by the legacy `init*Event()` methods
/// from their first three arguments (`type`, `bubbles`, `cancelable`).
/// Returns `None` while the event is being dispatched, when the DOM Standard
/// makes these methods do nothing.
fn legacy_init(arguments: &[Value]) -> Option<Object> {
    let event = receiver().filter(|event| !flag(event, "__dispatchFlag"))?;
    let event_type = arguments.first().map(Value::to_string).unwrap_or_default();
    event.set("type", Value::String(event_type));
    for (index, name) in [(1, "bubbles"), (2, "cancelable")] {
        event.set(
            name,
            Value::Boolean(arguments.get(index).is_some_and(crate::interfaces::truthy)),
        );
    }
    event.set("defaultPrevented", Value::Boolean(false));
    Some(event)
}

/// Reads legacy init argument `index` as a number, defaulting to zero.
fn number_argument(arguments: &[Value], index: usize) -> Value {
    Value::Number(match arguments.get(index) {
        Some(Value::Number(number)) => *number,
        Some(Value::Boolean(value)) => f64::from(u8::from(*value)),
        Some(Value::String(value)) => value.trim().parse().unwrap_or(0.0),
        _ => 0.0,
    })
}

/// Reads legacy init argument `index` as a boolean.
fn boolean_argument(arguments: &[Value], index: usize) -> Value {
    Value::Boolean(arguments.get(index).is_some_and(crate::interfaces::truthy))
}

/// Reads legacy init argument `index` as an object or `null`.
fn nullable_argument(arguments: &[Value], index: usize) -> Value {
    match arguments.get(index) {
        Some(value @ (Value::Object(_) | Value::Function(_) | Value::Array(_))) => value.clone(),
        _ => Value::Null,
    }
}

/// `UIEvent.prototype.initUIEvent(type, bubbles, cancelable, view, detail)`.
fn install_init_ui_event(prototype: &Object) {
    prototype.set_method(
        "initUIEvent",
        Arc::new(|arguments| {
            if let Some(event) = legacy_init(arguments) {
                event.set("view", nullable_argument(arguments, 3));
                event.set("detail", number_argument(arguments, 4));
            }
            Ok(Value::Undefined)
        }),
    );
}

/// `MouseEvent.prototype.initMouseEvent(type, bubbles, cancelable, view,
/// detail, screenX, screenY, clientX, clientY, ctrlKey, altKey, shiftKey,
/// metaKey, button, relatedTarget)`. `pageX`/`pageY` and `x`/`y` mirror the
/// client coordinates, as in [`constructors::mouse_event_constructor`].
fn install_init_mouse_event(prototype: &Object) {
    prototype.set_method(
        "initMouseEvent",
        Arc::new(|arguments| {
            let Some(event) = legacy_init(arguments) else {
                return Ok(Value::Undefined);
            };
            event.set("view", nullable_argument(arguments, 3));
            event.set("detail", number_argument(arguments, 4));
            for (index, names) in [
                (5, &["screenX"][..]),
                (6, &["screenY"][..]),
                (7, &["clientX", "pageX", "x"][..]),
                (8, &["clientY", "pageY", "y"][..]),
            ] {
                for name in names {
                    event.set(*name, number_argument(arguments, index));
                }
            }
            for (index, name) in [
                (9, "ctrlKey"),
                (10, "altKey"),
                (11, "shiftKey"),
                (12, "metaKey"),
            ] {
                event.set(name, boolean_argument(arguments, index));
            }
            event.set("button", number_argument(arguments, 13));
            event.set("relatedTarget", nullable_argument(arguments, 14));
            Ok(Value::Undefined)
        }),
    );
}

/// `KeyboardEvent.prototype.initKeyboardEvent(type, bubbles, cancelable,
/// view, key, location, ctrlKey, altKey, shiftKey, metaKey)`.
fn install_init_keyboard_event(prototype: &Object) {
    prototype.set_method(
        "initKeyboardEvent",
        Arc::new(|arguments| {
            let Some(event) = legacy_init(arguments) else {
                return Ok(Value::Undefined);
            };
            event.set("view", nullable_argument(arguments, 3));
            event.set(
                "key",
                Value::String(arguments.get(4).map(Value::to_string).unwrap_or_default()),
            );
            event.set("location", number_argument(arguments, 5));
            for (index, name) in [
                (6, "ctrlKey"),
                (7, "altKey"),
                (8, "shiftKey"),
                (9, "metaKey"),
            ] {
                event.set(name, boolean_argument(arguments, index));
            }
            Ok(Value::Undefined)
        }),
    );
}

/// The interface `document.createEvent(name)` creates, from the DOM
/// Standard's case-insensitive table of legacy names.
fn create_event_interface(name: &str) -> Option<&'static str> {
    Some(match name.to_ascii_lowercase().as_str() {
        "event" | "events" | "htmlevents" | "svgevents" => "Event",
        "customevent" => "CustomEvent",
        "uievent" | "uievents" => "UIEvent",
        "focusevent" => "FocusEvent",
        "mouseevent" | "mouseevents" => "MouseEvent",
        "dragevent" => "DragEvent",
        "keyboardevent" => "KeyboardEvent",
        "compositionevent" => "CompositionEvent",
        "touchevent" => "TouchEvent",
        "hashchangeevent" => "HashChangeEvent",
        "messageevent" => "MessageEvent",
        "storageevent" => "StorageEvent",
        "beforeunloadevent" => "BeforeUnloadEvent",
        _ => return None,
    })
}

/// Implements `document.createEvent(interface)`: a new, untrusted event of
/// the named interface with an empty `type`, to be set up with
/// `initEvent()`, `initCustomEvent()`, `initUIEvent()`, `initMouseEvent()`,
/// or `initKeyboardEvent()` before dispatch. Unknown names throw a
/// `NotSupportedError` `DOMException`.
///
/// Limitation: the DOM Standard's "initialized" flag is not tracked, so
/// dispatching an event that was never initialized does not throw
/// `InvalidStateError`; it dispatches with an empty type instead.
pub(crate) fn create_event(name: &str) -> JsResult<Value> {
    let Some(interface) = create_event_interface(name) else {
        return Err(crate::element::thrown_exception(
            "NotSupportedError",
            &format!("Document.createEvent(): the event interface {name:?} is not supported"),
        ));
    };
    let (constructor, _) = &interfaces().interfaces[interface];
    constructor.construct(&[Value::String(String::new())])
}

/// Builds an event of interface `name` with only the base `Event` members
/// and any init dictionary members copied over, for interfaces without a
/// dedicated constructor.
fn generic_constructor(name: &'static str) -> HostFunction {
    Arc::new(move |arguments| {
        let Value::Object(event) = constructors::plain_event_constructor(arguments)? else {
            return Ok(Value::Undefined);
        };
        if let Some(Value::Object(init)) = arguments.get(1) {
            for key in init.keys() {
                if !matches!(key.as_str(), "bubbles" | "cancelable" | "composed")
                    && let Some(value) = init.get(&key)
                {
                    event.set(key, value);
                }
            }
        }
        set_interface(&event, name);
        Ok(Value::Object(event))
    })
}

fn build() -> EventInterfaces {
    let mut interfaces: HashMap<&'static str, (Function, Object)> = HashMap::new();
    for &(name, parent, construct) in INTERFACES {
        let parent_prototype = parent.and_then(|parent| interfaces.get(parent).map(|(_, p)| p));
        let prototype = Object::with_prototype(parent_prototype.cloned());
        let construct: HostFunction = match construct {
            Some(construct) => Arc::new(move |arguments: &[Value]| {
                let event = construct(arguments)?;
                if let Value::Object(object) = &event {
                    set_interface(object, name);
                }
                Ok(event)
            }),
            None => generic_constructor(name),
        };
        // Event constructors historically also work without `new` here.
        let constructor = Function::from_host_constructor(name, Arc::clone(&construct), construct);
        crate::interfaces::attach(&constructor, &prototype);
        match name {
            "Event" => {
                install_event_methods(&prototype);
                for (phase, value) in PHASES {
                    constructor.set_read_only_property(phase, Value::Number(value));
                }
            }
            "UIEvent" => install_init_ui_event(&prototype),
            "MouseEvent" => {
                install_modifier_state(&prototype);
                install_init_mouse_event(&prototype);
            }
            "KeyboardEvent" => {
                install_modifier_state(&prototype);
                install_init_keyboard_event(&prototype);
            }
            _ => {}
        }
        interfaces.insert(name, (constructor, prototype));
    }
    EventInterfaces { interfaces }
}

/// The prototype of event interface `name` (`"Event"`, `"MouseEvent"`, ...).
pub(crate) fn prototype(name: &str) -> Option<Object> {
    interfaces()
        .interfaces
        .get(name)
        .map(|(_, prototype)| prototype.clone())
}

/// Makes `event` an instance of event interface `name`; unknown names leave
/// it unchanged.
pub(crate) fn set_interface(event: &Object, name: &str) {
    if let Some(prototype) = prototype(name) {
        event.set_prototype(Some(prototype));
    }
}

/// Registers every event interface as a realm global and `window` property.
pub(crate) fn register(realm: &mut Realm) -> JsResult<()> {
    for &(name, _, _) in INTERFACES {
        let (constructor, _) = &interfaces().interfaces[name];
        crate::interfaces::expose(realm, name, Value::Function(constructor.clone()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use js::{Realm, Value};

    #[test]
    fn events_inherit_from_their_interfaces() {
        let mut realm = Realm::new();
        super::register(&mut realm).unwrap();
        assert_eq!(
            realm.evaluate_script(
                "var k = new KeyboardEvent('keydown', {key: 'a', shiftKey: true, cancelable: true});\
                 k.preventDefault();\
                 [k instanceof KeyboardEvent, k instanceof UIEvent, k instanceof Event,\
                  k.defaultPrevented, k.getModifierState('Shift'), k.hasOwnProperty('preventDefault'),\
                  typeof Event.prototype.stopPropagation, Event.AT_TARGET,\
                  new ProgressEvent('load', {loaded: 3}).loaded,\
                  new CustomEvent('x', {detail: 1}) instanceof Event].join()"
            ),
            Ok(Value::String(
                "true,true,true,true,true,false,function,2,3,true".into()
            ))
        );
    }

    // The prototypes are process-wide, so this patches a method no other
    // test calls, and restores it.
    #[test]
    fn patched_event_methods_apply_to_every_event() {
        let mut realm = Realm::new();
        super::register(&mut realm).unwrap();
        assert_eq!(
            realm.evaluate_script(
                "var original = Event.prototype.composedPath;\
                 Event.prototype.composedPath = function () { return ['patched'].concat(original.call(this)); };\
                 var e = new MouseEvent('click', {cancelable: true});\
                 var path = e.composedPath(); Event.prototype.composedPath = original;\
                 path.length + ':' + path[0]"
            ),
            Ok(Value::String("1:patched".into()))
        );
    }
}
