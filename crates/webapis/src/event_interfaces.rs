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
    ("SubmitEvent", Some("Event"), None),
    ("StorageEvent", Some("Event"), None),
    ("BeforeUnloadEvent", Some("Event"), None),
    ("CloseEvent", Some("Event"), None),
    ("SecurityPolicyViolationEvent", Some("Event"), None),
];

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
            "MouseEvent" | "KeyboardEvent" => install_modifier_state(&prototype),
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
