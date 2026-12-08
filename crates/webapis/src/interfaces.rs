//! Interface objects and prototypes for host-constructed platform objects.
//!
//! Platform objects are built in Rust with per-instance closures
//! (`object.set_method(...)`). Pages, however, expect Web IDL interfaces: a
//! global constructor whose `prototype` carries the methods, so that
//! `XMLHttpRequest.prototype.open` exists, `instanceof` works, and patching
//! a prototype method (`EventTarget.prototype.addEventListener = ...`)
//! affects every instance.
//!
//! [`define`] creates such an interface object, and [`adopt`] turns an
//! instance built the old way into one of its instances: it links the
//! prototype and moves the instance's host methods into a hidden table
//! ([`Object::hoist_host_methods`]). Each prototype then gets one forwarding
//! method per name that calls the receiving instance's own closure, so
//! `original.apply(this, arguments)` from a patched method still reaches the
//! right instance.
//!
//! Limitations:
//! - Attribute accessors (`value`, `textContent`, ...) stay own properties of
//!   each instance; only methods live on prototypes.
//! - A forwarder called on an object without a matching hoisted method (for
//!   example `Object.create(Element.prototype)`) throws `TypeError: Illegal
//!   invocation`, unless the prototype had its own receiver-based method of
//!   that name, which is then used.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use js::{Function, HostFunction, JsError, JsResult, Object, Value};

/// Bookkeeping kept on each interface prototype object.
#[derive(Default)]
struct PrototypeState {
    /// Method names with a forwarder reachable from this prototype (its own
    /// or an ancestor's), so [`adopt`] skips the chain walk next time.
    resolved: Mutex<HashSet<String>>,
}

fn state(prototype: &Object) -> Arc<PrototypeState> {
    if let Some(state) = prototype.internal::<PrototypeState>() {
        return state;
    }
    let state = Arc::new(PrototypeState::default());
    prototype.set_internal(Arc::clone(&state));
    state
}

/// Builds the `TypeError` thrown for calls on the wrong kind of receiver.
pub(crate) fn illegal_invocation() -> JsError {
    js::JsError::thrown(type_error("Illegal invocation"))
}

/// A `TypeError` value with `message`.
pub(crate) fn type_error(message: &str) -> Value {
    let error = Object::with_prototype(Some(js::runtime::error_prototype("TypeError")));
    error.set("name", Value::String("TypeError".into()));
    error.set("message", Value::String(message.into()));
    Value::Object(error)
}

/// Creates the interface object `name` and its prototype.
///
/// The prototype inherits from `parent` (another interface prototype) when
/// given, and refers back to the constructor through a non-enumerable
/// `constructor`. Calling the constructor without `new` throws; `new` runs
/// `construct` when given and otherwise throws `TypeError: Illegal
/// constructor`, as for abstract interfaces such as `Node`.
pub(crate) fn define(
    name: &'static str,
    parent: Option<&Object>,
    construct: Option<HostFunction>,
) -> (Function, Object) {
    let prototype = Object::with_prototype(parent.cloned());
    let construct = construct
        .unwrap_or_else(|| Arc::new(|_| Err(JsError::thrown(type_error("Illegal constructor")))));
    let constructor = Function::from_host_constructor(
        name,
        Arc::new(move |_| {
            Err(JsError::thrown(type_error(&format!(
                "Failed to construct '{name}': Please use the 'new' operator"
            ))))
        }),
        construct,
    );
    attach(&constructor, &prototype);
    (constructor, prototype)
}

/// The process-wide prototype of interface `name`, created on first use.
///
/// Used for interfaces whose instances are created without access to a
/// realm (`Headers`, `Request`, `Response`, ...). Like the engine's built-in
/// prototypes, it is shared by every realm in the process.
pub(crate) fn shared_prototype(name: &'static str) -> Object {
    static PROTOTYPES: std::sync::OnceLock<Mutex<std::collections::HashMap<&'static str, Object>>> =
        std::sync::OnceLock::new();
    PROTOTYPES
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .entry(name)
        .or_default()
        .clone()
}

/// Links an existing constructor and prototype the way interface objects
/// are linked: a read-only `prototype` and a non-enumerable `constructor`.
pub(crate) fn attach(constructor: &Function, prototype: &Object) {
    constructor.set_read_only_property("prototype", Value::Object(prototype.clone()));
    prototype.set("constructor", Value::Function(constructor.clone()));
    prototype.set_enumerable("constructor", false);
}

/// The interface name a prototype belongs to, from its `constructor`.
fn interface_name(prototype: &Object) -> Option<String> {
    match prototype.get_own("constructor") {
        Some(Value::Function(constructor)) => Some(constructor.name().to_owned()),
        _ => None,
    }
}

/// The interface that defines a well-known DOM method, so its forwarder is
/// placed on that interface's prototype rather than the most derived one.
fn home_interface(method: &str) -> Option<&'static str> {
    Some(match method {
        "addEventListener" | "removeEventListener" | "dispatchEvent" => "EventTarget",
        "appendChild"
        | "insertBefore"
        | "removeChild"
        | "replaceChild"
        | "cloneNode"
        | "contains"
        | "hasChildNodes"
        | "getRootNode"
        | "isSameNode"
        | "isEqualNode"
        | "compareDocumentPosition"
        | "normalize"
        | "lookupPrefix"
        | "lookupNamespaceURI"
        | "isDefaultNamespace" => "Node",
        "getAttribute"
        | "setAttribute"
        | "removeAttribute"
        | "hasAttribute"
        | "hasAttributes"
        | "toggleAttribute"
        | "getAttributeNames"
        | "getAttributeNS"
        | "setAttributeNS"
        | "removeAttributeNS"
        | "hasAttributeNS"
        | "getAttributeNode"
        | "querySelector"
        | "querySelectorAll"
        | "closest"
        | "matches"
        | "webkitMatchesSelector"
        | "getElementsByTagName"
        | "getElementsByTagNameNS"
        | "getElementsByClassName"
        | "getBoundingClientRect"
        | "getClientRects"
        | "append"
        | "prepend"
        | "remove"
        | "before"
        | "after"
        | "replaceWith"
        | "replaceChildren"
        | "insertAdjacentHTML"
        | "insertAdjacentElement"
        | "insertAdjacentText"
        | "scrollIntoView"
        | "scroll"
        | "scrollTo"
        | "scrollBy"
        | "attachShadow"
        | "animate"
        | "getAnimations"
        | "requestFullscreen"
        | "setPointerCapture"
        | "releasePointerCapture"
        | "hasPointerCapture"
        | "checkVisibility" => "Element",
        "click" | "focus" | "blur" | "attachInternals" => "HTMLElement",
        _ => return None,
    })
}

/// Makes `instance` an instance of the interface whose prototype is
/// `prototype`.
///
/// The instance's prototype becomes `prototype`, its own host methods move
/// to its hidden method table, and every moved name gets a forwarder on the
/// prototype chain (on the defining interface for well-known DOM methods,
/// otherwise on `prototype` itself) unless one is already reachable.
pub(crate) fn adopt(instance: &Object, prototype: &Object) {
    instance.set_prototype(Some(prototype.clone()));
    let names = instance.hoist_host_methods();
    if names.is_empty() {
        return;
    }
    let state = state(prototype);
    for name in names {
        if state.resolved.lock().unwrap().contains(&name) {
            continue;
        }
        install_forwarder(prototype, &name);
        state.resolved.lock().unwrap().insert(name);
    }
}

/// Installs forwarders for `names` on `prototype` before any instance
/// exists, so `Interface.prototype.method` is available (and patchable) as
/// soon as the interface is registered. Instances adopted later share them.
pub(crate) fn declare_methods(prototype: &Object, names: &[&str]) {
    let state = state(prototype);
    for name in names {
        if state.resolved.lock().unwrap().contains(*name) {
            continue;
        }
        install_forwarder(prototype, name);
        state.resolved.lock().unwrap().insert((*name).to_owned());
    }
}

/// Declares a Web IDL accessor on an interface prototype.
///
/// The accessor receives the object used as `this`, allowing instances to
/// retain native state while sharing one prototype binding.
pub(crate) fn declare_receiver_accessor(
    prototype: &Object,
    name: &str,
    getter: Option<Function>,
    setter: Option<Function>,
) {
    prototype.define_receiver_accessor(name, getter, setter);
}

/// The DOM methods with a well-known home interface (see
/// [`home_interface`]), declared up front by the DOM registration.
pub(crate) const DOM_METHODS: &[&str] = &[
    "addEventListener",
    "removeEventListener",
    "dispatchEvent",
    "appendChild",
    "insertBefore",
    "removeChild",
    "replaceChild",
    "cloneNode",
    "contains",
    "hasChildNodes",
    "getRootNode",
    "isSameNode",
    "isEqualNode",
    "compareDocumentPosition",
    "normalize",
    "lookupPrefix",
    "lookupNamespaceURI",
    "isDefaultNamespace",
    "getAttribute",
    "setAttribute",
    "removeAttribute",
    "hasAttribute",
    "hasAttributes",
    "toggleAttribute",
    "getAttributeNames",
    "getAttributeNS",
    "setAttributeNS",
    "removeAttributeNS",
    "hasAttributeNS",
    "querySelector",
    "querySelectorAll",
    "closest",
    "matches",
    "webkitMatchesSelector",
    "getElementsByTagName",
    "getElementsByClassName",
    "getBoundingClientRect",
    "getClientRects",
    "append",
    "prepend",
    "remove",
    "before",
    "after",
    "replaceWith",
    "replaceChildren",
    "insertAdjacentHTML",
    "insertAdjacentElement",
    "insertAdjacentText",
    "scrollIntoView",
    "scroll",
    "scrollTo",
    "scrollBy",
    "attachShadow",
    "animate",
    "click",
    "focus",
    "blur",
];

/// Places a forwarder for `name` on the right prototype in `prototype`'s
/// chain, unless one is already there.
fn install_forwarder(prototype: &Object, name: &str) {
    let mut home = prototype.clone();
    if let Some(interface) = home_interface(name) {
        let mut link = Some(prototype.clone());
        while let Some(candidate) = link {
            if interface_name(&candidate).as_deref() == Some(interface) {
                home = candidate;
                break;
            }
            link = candidate.prototype();
        }
    }
    let home_state = state(&home);
    if home_state.resolved.lock().unwrap().contains(name) {
        return;
    }
    let fallback = match home.get_own(name) {
        Some(Value::Function(original)) => Some(original),
        _ => None,
    };
    home.set(name, Value::Function(forwarder(name, fallback)));
    home.set_enumerable(name, true);
    home_state.resolved.lock().unwrap().insert(name.to_owned());
}

/// A prototype method that calls the receiver's hoisted method `name`, or
/// `fallback` with the same receiver when it has none.
pub(crate) fn forwarder(name: &str, fallback: Option<Function>) -> Function {
    let key = name.to_owned();
    Function::from_host(
        name,
        Arc::new(move |arguments| {
            let this = js::runtime::host_this();
            let method = match &this {
                Value::Object(object) | Value::Array(object) => object.host_method(&key),
                _ => None,
            };
            match (method, &fallback) {
                (Some(method), _) => method.call_with_this(this, arguments),
                (None, Some(fallback)) => fallback.call_with_this(this, arguments),
                (None, None) => Err(illegal_invocation()),
            }
        }),
    )
}

/// Builds an object that is its own event target: it gets own
/// `addEventListener`/`removeEventListener`/`dispatchEvent` closures bound
/// to a fresh listener list (hoisted onto `EventTarget.prototype` once the
/// object is [`adopt`]ed) and an `on<type>` handler attribute for each of
/// `handlers`. Returns the object and its listener state, which
/// [`crate::event::dispatch_event_target`] fires events at.
pub(crate) fn host_event_target(
    evaluator: Option<js::ScriptEvaluator>,
    handlers: &[&str],
    interface: &'static str,
) -> (Object, crate::event::EventTargetRef) {
    let object = Object::new();
    let target: crate::event::EventTargetRef =
        Arc::new(Mutex::new(crate::event::EventTarget::default()));
    target.lock().unwrap().evaluator = evaluator.clone();
    crate::event_handler::define_handlers(
        &object,
        &crate::event_handler::HandlerContext::new(Arc::clone(&target), evaluator),
        handlers,
    );
    let add_target = Arc::clone(&target);
    object.set_method(
        "addEventListener",
        Arc::new(move |arguments| {
            crate::event::add_event_listener_to_target(&add_target, arguments, interface)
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
            Some(object) => {
                crate::event::dispatch_event_target(&dispatch_target, &object, arguments)
            }
            None => Ok(Value::Boolean(true)),
        }),
    );
    (object, target)
}

/// Dispatches a new, non-bubbling event of `event_type` at a host event
/// target, logging (not propagating) listener failures.
pub(crate) fn fire_simple_event(
    target: &crate::event::EventTargetRef,
    object: &Object,
    event_type: &str,
) {
    let event = crate::event::event_object(event_type.to_owned(), false, false);
    if let Err(error) = crate::event::dispatch_event_target(target, object, &[Value::Object(event)])
    {
        log::warn!("{event_type} event dispatch failed: {error}");
    }
}

/// A JavaScript array holding `values`.
pub(crate) fn array(values: Vec<Value>) -> Value {
    let array = Object::new();
    let length = values.len();
    for (index, value) in values.into_iter().enumerate() {
        array.set(index.to_string(), value);
    }
    array.set("length", Value::Number(length as f64));
    Value::Array(array)
}

/// JavaScript `ToBoolean`.
pub(crate) fn truthy(value: &Value) -> bool {
    match value {
        Value::Undefined | Value::Null => false,
        Value::Boolean(value) => *value,
        Value::Number(number) => *number != 0.0 && !number.is_nan(),
        Value::String(text) => !text.is_empty(),
        Value::Function(_) | Value::Object(_) | Value::Array(_) => true,
    }
}

/// Defines `name` as a global of `realm` and a property of its `window`.
pub(crate) fn expose(realm: &mut js::Realm, name: &str, value: Value) -> JsResult<()> {
    realm.register_global_value(name, value.clone())?;
    if let Some(Value::Object(window)) = realm.registered_global_value("window") {
        window.set(name, value);
        window.set_enumerable(name, false);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use js::{Object, Realm, Value};

    fn realm_with_widget() -> Realm {
        let mut realm = Realm::new();
        let (constructor, prototype) =
            super::define("Widget", None, Some(Arc::new(|_| Ok(Value::Undefined))));
        let instance = Object::new();
        instance.set("label", Value::String("a".into()));
        let label = instance.downgrade();
        instance.set_method(
            "describe",
            Arc::new(move |arguments| {
                let suffix = arguments.first().map(Value::to_string).unwrap_or_default();
                let label = label.upgrade().and_then(|object| object.get("label"));
                Ok(Value::String(format!(
                    "{}{suffix}",
                    label.map(|v| v.to_string()).unwrap_or_default()
                )))
            }),
        );
        super::adopt(&instance, &prototype);
        realm
            .register_global_value("Widget", Value::Function(constructor))
            .unwrap();
        realm
            .register_global_value("widget", Value::Object(instance))
            .unwrap();
        realm
    }

    #[test]
    fn adopted_instances_use_prototype_methods() {
        let realm = realm_with_widget();
        assert_eq!(
            realm.evaluate_script(
                "[typeof Widget.prototype.describe, widget instanceof Widget,\
                  widget.hasOwnProperty('describe'), widget.describe('!'),\
                  Widget.prototype.constructor === Widget].join()"
            ),
            Ok(Value::String("function,true,false,a!,true".into()))
        );
    }

    #[test]
    fn patched_prototype_methods_reach_the_original() {
        let realm = realm_with_widget();
        assert_eq!(
            realm.evaluate_script(
                "var original = Widget.prototype.describe; var calls = 0;\
                 Widget.prototype.describe = function () { calls++; return original.apply(this, arguments) + '?'; };\
                 widget.describe('!') + calls"
            ),
            Ok(Value::String("a!?1".into()))
        );
    }

    #[test]
    fn forwarders_reject_foreign_receivers() {
        let realm = realm_with_widget();
        assert_eq!(
            realm.evaluate_script(
                "try { Widget.prototype.describe.call({}); 'no error' } catch (e) { e.name + ': ' + e.message }"
            ),
            Ok(Value::String("TypeError: Illegal invocation".into()))
        );
        assert_eq!(
            realm.evaluate_script("try { Widget(); 'no error' } catch (e) { e.name }"),
            Ok(Value::String("TypeError".into()))
        );
    }
}
