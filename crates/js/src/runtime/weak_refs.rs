//! `WeakRef` and `FinalizationRegistry`.
//!
//! The engine has no tracing garbage collector: values are reference
//! counted, and an object that is unreachable from scripts may still be
//! alive. Both built-ins are therefore conservative but valid
//! implementations of the specification, which never requires a target to
//! be collected:
//!
//! - A `WeakRef` keeps its target alive, so `deref()` always returns the
//!   target it was created with.
//! - A `FinalizationRegistry` records registrations so `unregister()` works
//!   and reports whether anything was removed, but its cleanup callback is
//!   never called, because targets are never observed being collected.

use std::sync::{Arc, Mutex, OnceLock};

use super::host_this;
use crate::{Function, JsError, JsResult, Object, Value};

/// The native state of one `WeakRef`.
struct WeakRefState {
    target: Value,
}

/// One `FinalizationRegistry.prototype.register()` call.
struct Registration {
    /// The held value is kept for the cleanup callback, which never runs.
    _held: Value,
    token: Option<Value>,
}

/// The native state of one `FinalizationRegistry`.
struct RegistryState {
    /// Kept so the callback lives as long as the registry, as the
    /// specification requires, although it is never called.
    _cleanup: Function,
    registrations: Mutex<Vec<Registration>>,
}

fn type_error(message: &str) -> JsError {
    let error = Object::with_prototype(Some(super::errors::kind_prototype("TypeError")));
    error.set("message", Value::String(message.into()));
    JsError::thrown(Value::Object(error))
}

/// Whether `value` may be held weakly. Symbols, which the specification
/// also allows, are not a distinct value kind in this engine.
fn can_be_held_weakly(value: &Value) -> bool {
    matches!(
        value,
        Value::Object(_) | Value::Array(_) | Value::Function(_)
    )
}

/// The receiver of the running host method as an object.
fn host_this_object() -> JsResult<Object> {
    match host_this() {
        Value::Object(object) | Value::Array(object) => Ok(object),
        _ => Err(type_error("method called on an incompatible receiver")),
    }
}

fn weak_ref_prototype() -> Object {
    static PROTOTYPE: OnceLock<Object> = OnceLock::new();
    PROTOTYPE
        .get_or_init(|| {
            let prototype = Object::new();
            prototype.set_method(
                "deref",
                Arc::new(|_| {
                    let this = host_this_object()?;
                    let state = this.internal::<WeakRefState>().ok_or_else(|| {
                        type_error("WeakRef.prototype.deref called on an incompatible receiver")
                    })?;
                    Ok(state.target.clone())
                }),
            );
            prototype.set_enumerable("deref", false);
            prototype.set("@@toStringTag", Value::String("WeakRef".into()));
            prototype.set_enumerable("@@toStringTag", false);
            prototype
        })
        .clone()
}

/// The shared `WeakRef` constructor.
pub(crate) fn weak_ref_constructor() -> Function {
    static CONSTRUCTOR: OnceLock<Function> = OnceLock::new();
    CONSTRUCTOR
        .get_or_init(|| {
            let constructor = Function::from_host_constructor(
                "WeakRef",
                Arc::new(|_| Err(type_error("Constructor WeakRef requires 'new'"))),
                Arc::new(|arguments| {
                    let target = arguments.first().cloned().unwrap_or(Value::Undefined);
                    if !can_be_held_weakly(&target) {
                        return Err(type_error("WeakRef: invalid target"));
                    }
                    let object = Object::with_prototype(Some(weak_ref_prototype()));
                    object.set_internal(Arc::new(WeakRefState { target }));
                    Ok(Value::Object(object))
                }),
            );
            constructor.set_own("length", Value::Number(1.0));
            constructor.set_own("prototype", Value::Object(weak_ref_prototype()));
            let prototype = weak_ref_prototype();
            prototype.set("constructor", Value::Function(constructor.clone()));
            prototype.set_enumerable("constructor", false);
            constructor
        })
        .clone()
}

fn registry_state(this: &Object) -> JsResult<Arc<RegistryState>> {
    this.internal::<RegistryState>()
        .ok_or_else(|| type_error("FinalizationRegistry method called on an incompatible receiver"))
}

fn registry_prototype() -> Object {
    static PROTOTYPE: OnceLock<Object> = OnceLock::new();
    PROTOTYPE
        .get_or_init(|| {
            let prototype = Object::new();
            prototype.set_method(
                "register",
                Arc::new(|arguments| {
                    let this = host_this_object()?;
                    let state = registry_state(&this)?;
                    let target = arguments.first().cloned().unwrap_or(Value::Undefined);
                    let held = arguments.get(1).cloned().unwrap_or(Value::Undefined);
                    if !can_be_held_weakly(&target) {
                        return Err(type_error("FinalizationRegistry.register: invalid target"));
                    }
                    if target == held {
                        return Err(type_error(
                            "FinalizationRegistry.register: target and held value must differ",
                        ));
                    }
                    let token = match arguments.get(2) {
                        None | Some(Value::Undefined) => None,
                        Some(token) if can_be_held_weakly(token) => Some(token.clone()),
                        Some(_) => {
                            return Err(type_error(
                                "FinalizationRegistry.register: invalid unregister token",
                            ));
                        }
                    };
                    state
                        .registrations
                        .lock()
                        .unwrap()
                        .push(Registration { _held: held, token });
                    Ok(Value::Undefined)
                }),
            );
            prototype.set_method(
                "unregister",
                Arc::new(|arguments| {
                    let this = host_this_object()?;
                    let state = registry_state(&this)?;
                    let token = arguments.first().cloned().unwrap_or(Value::Undefined);
                    if !can_be_held_weakly(&token) {
                        return Err(type_error(
                            "FinalizationRegistry.unregister: invalid unregister token",
                        ));
                    }
                    let mut registrations = state.registrations.lock().unwrap();
                    let before = registrations.len();
                    registrations
                        .retain(|registration| registration.token.as_ref() != Some(&token));
                    Ok(Value::Boolean(registrations.len() != before))
                }),
            );
            // `cleanupSome` is a stage-2 proposal; pages feature-test it, so
            // it is deliberately absent.
            for name in ["register", "unregister"] {
                prototype.set_enumerable(name, false);
            }
            prototype.set(
                "@@toStringTag",
                Value::String("FinalizationRegistry".into()),
            );
            prototype.set_enumerable("@@toStringTag", false);
            prototype
        })
        .clone()
}

/// The shared `FinalizationRegistry` constructor.
pub(crate) fn finalization_registry_constructor() -> Function {
    static CONSTRUCTOR: OnceLock<Function> = OnceLock::new();
    CONSTRUCTOR
        .get_or_init(|| {
            let constructor = Function::from_host_constructor(
                "FinalizationRegistry",
                Arc::new(|_| {
                    Err(type_error(
                        "Constructor FinalizationRegistry requires 'new'",
                    ))
                }),
                Arc::new(|arguments| {
                    let Some(Value::Function(cleanup)) = arguments.first() else {
                        return Err(type_error("FinalizationRegistry: cleanup must be callable"));
                    };
                    let object = Object::with_prototype(Some(registry_prototype()));
                    object.set_internal(Arc::new(RegistryState {
                        _cleanup: cleanup.clone(),
                        registrations: Mutex::new(Vec::new()),
                    }));
                    Ok(Value::Object(object))
                }),
            );
            constructor.set_own("length", Value::Number(1.0));
            constructor.set_own("prototype", Value::Object(registry_prototype()));
            let prototype = registry_prototype();
            prototype.set("constructor", Value::Function(constructor.clone()));
            prototype.set_enumerable("constructor", false);
            constructor
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use crate::{Realm, Value};

    fn run(source: &str) -> Value {
        Realm::new().evaluate_script(source).unwrap()
    }

    #[test]
    fn weak_ref_derefs_to_its_target() {
        assert_eq!(
            run("var o = {a: 1}; var r = new WeakRef(o);\
                 [r.deref() === o, r instanceof WeakRef, typeof WeakRef.prototype.deref,\
                  Object.prototype.toString.call(r)].join()"),
            Value::String("true,true,function,[object WeakRef]".into())
        );
        assert_eq!(
            run("try { new WeakRef(1); 'no error' } catch (e) { e instanceof TypeError }"),
            Value::Boolean(true)
        );
    }

    #[test]
    fn finalization_registry_tracks_registrations() {
        assert_eq!(
            run(
                "var calls = 0; var r = new FinalizationRegistry(function () { calls++; });\
                 var token = {}; r.register({}, 'held', token); r.register({}, 'other');\
                 [r.unregister(token), r.unregister(token), calls, r instanceof FinalizationRegistry].join()"
            ),
            Value::String("true,false,0,true".into())
        );
        assert_eq!(
            run(
                "try { new FinalizationRegistry(); 'no error' } catch (e) { e instanceof TypeError }"
            ),
            Value::Boolean(true)
        );
    }

    #[test]
    fn weak_refs_are_available_to_the_bytecode_vm() {
        assert_eq!(
            crate::eval("typeof WeakRef + typeof FinalizationRegistry + typeof globalThis"),
            Ok(Value::String("functionfunctionobject".into()))
        );
    }
}
