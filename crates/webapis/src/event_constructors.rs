//! Constructible JavaScript event interfaces (`new Event(...)` and friends).
//!
//! Every interface registered here is a host function that can be both
//! called and used with `new`. Calling without `new` is accepted for
//! compatibility with older scripts in this repository, although the DOM
//! Standard throws a `TypeError` in that case.
//!
//! Limitation: constructed events are plain objects, so `instanceof Event`
//! and prototype inspection do not reflect the interface hierarchy.

use std::sync::Arc;

use js::{Function, HostFunction, JsError, JsResult, Object, Realm, Value};

use crate::event::{
    custom_event_constructor, event_object, hashchange_event_constructor, input_event_constructor,
};

/// Reads a dictionary member, treating `undefined` as absent.
fn member(init: Option<&Object>, name: &str) -> Option<Value> {
    init.and_then(|init| init.get(name))
        .filter(|value| !matches!(value, Value::Undefined))
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Undefined | Value::Null => false,
        Value::Boolean(value) => *value,
        Value::Number(value) => *value != 0.0 && !value.is_nan(),
        Value::String(value) => !value.is_empty(),
        Value::Function(_) | Value::Object(_) | Value::Array(_) => true,
    }
}

fn boolean(init: Option<&Object>, name: &str) -> bool {
    member(init, name).is_some_and(|value| truthy(&value))
}

fn number(init: Option<&Object>, name: &str) -> f64 {
    match member(init, name) {
        Some(Value::Number(value)) => value,
        Some(Value::Boolean(value)) => f64::from(u8::from(value)),
        Some(Value::String(value)) => value.trim().parse().unwrap_or(0.0),
        _ => 0.0,
    }
}

fn string(init: Option<&Object>, name: &str) -> String {
    member(init, name).map_or_else(String::new, |value| value.to_string())
}

fn init_dictionary(arguments: &[Value]) -> Option<&Object> {
    match arguments.get(1) {
        Some(Value::Object(init) | Value::Array(init)) => Some(init),
        _ => None,
    }
}

/// Builds the shared `Event` part of a constructed event: `type`, the
/// `bubbles`/`cancelable`/`composed` flags, and the DOM methods.
fn base_event(interface: &str, arguments: &[Value]) -> JsResult<Object> {
    let Some(event_type) = arguments.first() else {
        return Err(JsError::new(format!(
            "TypeError: {interface} constructor requires an event type"
        )));
    };
    let init = init_dictionary(arguments);
    let event = event_object(
        event_type.to_string(),
        boolean(init, "bubbles"),
        boolean(init, "cancelable"),
    );
    event.set("composed", Value::Boolean(boolean(init, "composed")));
    Ok(event)
}

/// Implements the DOM Standard's `Event(type, eventInitDict)` constructor,
/// honoring the `bubbles`, `cancelable`, and `composed` members.
pub(crate) fn plain_event_constructor(arguments: &[Value]) -> JsResult<Value> {
    base_event("Event", arguments).map(Value::Object)
}

/// Adds the `UIEvent` members `view`, `detail`, and legacy `which`.
fn add_ui_event_members(event: &Object, init: Option<&Object>) {
    event.set("view", member(init, "view").unwrap_or(Value::Null));
    event.set("detail", Value::Number(number(init, "detail")));
    event.set("which", Value::Number(number(init, "which")));
}

/// Adds the modifier members shared by mouse and keyboard events and their
/// `getModifierState()` method.
fn add_modifier_members(event: &Object, init: Option<&Object>) {
    let ctrl = boolean(init, "ctrlKey");
    let shift = boolean(init, "shiftKey");
    let alt = boolean(init, "altKey");
    let meta = boolean(init, "metaKey");
    event.set("ctrlKey", Value::Boolean(ctrl));
    event.set("shiftKey", Value::Boolean(shift));
    event.set("altKey", Value::Boolean(alt));
    event.set("metaKey", Value::Boolean(meta));
    event.set_method(
        "getModifierState",
        Arc::new(move |arguments| {
            let key = arguments.first().map_or_else(String::new, Value::to_string);
            Ok(Value::Boolean(match key.as_str() {
                "Control" => ctrl,
                "Shift" => shift,
                "Alt" => alt,
                "Meta" => meta,
                _ => false,
            }))
        }),
    );
}

/// Implements the UI Events `UIEvent(type, eventInitDict)` constructor.
pub(crate) fn ui_event_constructor(arguments: &[Value]) -> JsResult<Value> {
    let event = base_event("UIEvent", arguments)?;
    add_ui_event_members(&event, init_dictionary(arguments));
    Ok(Value::Object(event))
}

/// Implements the UI Events `FocusEvent(type, eventInitDict)` constructor.
///
/// `relatedTarget` defaults to `null`.
pub(crate) fn focus_event_constructor(arguments: &[Value]) -> JsResult<Value> {
    let event = base_event("FocusEvent", arguments)?;
    let init = init_dictionary(arguments);
    add_ui_event_members(&event, init);
    event.set(
        "relatedTarget",
        member(init, "relatedTarget").unwrap_or(Value::Null),
    );
    Ok(Value::Object(event))
}

/// Implements the UI Events `MouseEvent(type, eventInitDict)` constructor.
///
/// Coordinates are CSS pixels and default to zero. `pageX`/`pageY` and
/// `x`/`y` mirror `clientX`/`clientY` because this runtime has no scroll
/// offset at construction time. `PointerEvent` reuses this constructor and
/// adds `pointerId`, `pointerType`, and `isPrimary`.
pub(crate) fn mouse_event_constructor(arguments: &[Value]) -> JsResult<Value> {
    let event = base_event("MouseEvent", arguments)?;
    let init = init_dictionary(arguments);
    add_ui_event_members(&event, init);
    add_modifier_members(&event, init);
    for name in [
        "screenX",
        "screenY",
        "clientX",
        "clientY",
        "movementX",
        "movementY",
    ] {
        event.set(name, Value::Number(number(init, name)));
    }
    let client_x = number(init, "clientX");
    let client_y = number(init, "clientY");
    for (name, value) in [
        ("pageX", client_x),
        ("pageY", client_y),
        ("x", client_x),
        ("y", client_y),
        ("offsetX", 0.0),
        ("offsetY", 0.0),
    ] {
        event.set(name, Value::Number(value));
    }
    event.set("button", Value::Number(number(init, "button")));
    event.set("buttons", Value::Number(number(init, "buttons")));
    event.set(
        "relatedTarget",
        member(init, "relatedTarget").unwrap_or(Value::Null),
    );
    Ok(Value::Object(event))
}

/// Implements the Pointer Events `PointerEvent(type, eventInitDict)`
/// constructor on top of [`mouse_event_constructor`].
pub(crate) fn pointer_event_constructor(arguments: &[Value]) -> JsResult<Value> {
    let Value::Object(event) = mouse_event_constructor(arguments)? else {
        return Err(JsError::runtime(
            "MouseEvent constructor returned a non-object",
        ));
    };
    let init = init_dictionary(arguments);
    event.set("pointerId", Value::Number(number(init, "pointerId")));
    event.set("pointerType", Value::String(string(init, "pointerType")));
    event.set("isPrimary", Value::Boolean(boolean(init, "isPrimary")));
    Ok(Value::Object(event))
}

/// Implements the UI Events `KeyboardEvent(type, eventInitDict)` constructor.
///
/// `key` and `code` default to the empty string; `location`, `keyCode`, and
/// `charCode` default to zero; `repeat` and `isComposing` default to `false`.
pub(crate) fn keyboard_event_constructor(arguments: &[Value]) -> JsResult<Value> {
    let event = base_event("KeyboardEvent", arguments)?;
    let init = init_dictionary(arguments);
    add_ui_event_members(&event, init);
    add_modifier_members(&event, init);
    event.set("key", Value::String(string(init, "key")));
    event.set("code", Value::String(string(init, "code")));
    for name in ["location", "keyCode", "charCode"] {
        event.set(name, Value::Number(number(init, name)));
    }
    event.set("repeat", Value::Boolean(boolean(init, "repeat")));
    event.set("isComposing", Value::Boolean(boolean(init, "isComposing")));
    Ok(Value::Object(event))
}

/// Wraps `constructor` as a JavaScript function usable with and without `new`.
fn interface(name: &str, constructor: Constructor) -> Function {
    let function: HostFunction = Arc::new(constructor);
    Function::from_host_constructor(name, Arc::clone(&function), function)
}

/// The event interfaces installed by [`register`], in registration order.
/// A host event constructor.
type Constructor = fn(&[Value]) -> JsResult<Value>;

const INTERFACES: &[(&str, Constructor)] = &[
    ("Event", plain_event_constructor),
    ("CustomEvent", custom_event_constructor),
    ("UIEvent", ui_event_constructor),
    ("FocusEvent", focus_event_constructor),
    ("MouseEvent", mouse_event_constructor),
    ("PointerEvent", pointer_event_constructor),
    ("KeyboardEvent", keyboard_event_constructor),
    ("InputEvent", input_event_constructor),
    ("HashChangeEvent", hashchange_event_constructor),
];

/// Registers the constructible event interfaces as realm globals and, when
/// a `window` global exists, as properties of that Window object.
///
/// Registering again replaces earlier (possibly non-constructible)
/// registrations, so callers may run this after both Window and Document
/// registration.
pub(crate) fn register(realm: &mut Realm) -> JsResult<()> {
    let window = match realm.registered_global_value("window") {
        Some(Value::Object(window)) => Some(window),
        _ => None,
    };
    for (name, constructor) in INTERFACES {
        let function = interface(name, *constructor);
        realm.register_global_value(*name, Value::Function(function.clone()))?;
        if let Some(window) = &window {
            window.set(*name, Value::Function(function));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use js::{Realm, Value};

    fn realm() -> Realm {
        let mut realm = Realm::new();
        crate::register_window(&mut realm).unwrap();
        realm
    }

    fn eval(realm: &Realm, script: &str) -> Value {
        realm
            .evaluate_script(script)
            .unwrap_or_else(|error| panic!("{script}: {error:?}"))
    }

    #[test]
    fn event_constructors_work_with_new_and_init_dictionaries() {
        let realm = realm();
        assert_eq!(
            eval(
                &realm,
                "var e = new Event('x', {bubbles: true, cancelable: 1, composed: true});\
                 e.type + e.bubbles + e.cancelable + e.composed + e.defaultPrevented",
            ),
            Value::String("xtruetruetruefalse".into())
        );
        assert_eq!(
            eval(
                &realm,
                "new CustomEvent('c', {detail: 3}).detail + ',' +\
                  new MouseEvent('click', {clientX: 4, ctrlKey: true}).clientX + ',' +\
                  new MouseEvent('click', {ctrlKey: true}).getModifierState('Control') + ',' +\
                  new KeyboardEvent('keydown', {key: 'a'}).key + ',' +\
                  new KeyboardEvent('keydown').bubbles + ',' +\
                  new FocusEvent('focus').relatedTarget + ',' +\
                  new InputEvent('input', {data: 'z'}).data + ',' + (window.Event === Event)",
            ),
            Value::String("3,4,true,a,false,null,z,true".into())
        );
    }

    #[test]
    fn event_constructor_requires_a_type() {
        let realm = realm();
        assert!(realm.evaluate_script("new Event()").is_err());
    }
}
