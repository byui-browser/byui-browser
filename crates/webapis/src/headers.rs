//! JavaScript binding for the Fetch `Headers` collection.

use std::sync::{Arc, Mutex};

use js::{Function, JsError, JsResult, Object, Realm, Value};
use net::{HeaderGuard, Headers as HeaderList, RequestError};

fn build(arguments: &[Value]) -> JsResult<Value> {
    let headers = parse(arguments.first(), HeaderGuard::None)?;
    Ok(Value::Object(wrap(Arc::new(Mutex::new(headers)))))
}

fn header_result(result: Result<(), RequestError>, guard: HeaderGuard) -> JsResult<()> {
    match result {
        Ok(()) => Ok(()),
        Err(RequestError::ForbiddenHeader(_)) if guard == HeaderGuard::Response => Ok(()),
        Err(error) => Err(JsError::thrown(crate::interfaces::type_error(
            &error.to_string(),
        ))),
    }
}

/// Reads the supported Headers initialization forms with the given guard.
pub(crate) fn parse(value: Option<&Value>, guard: HeaderGuard) -> JsResult<HeaderList> {
    let mut headers = HeaderList::with_guard(guard);
    if let Some(init) = value {
        match init {
            Value::Null | Value::Undefined => {}
            Value::Array(pairs) => {
                let length = pairs
                    .get("length")
                    .and_then(|value| match value {
                        Value::Number(n) if n >= 0.0 => Some(n as usize),
                        _ => None,
                    })
                    .unwrap_or(0);
                for index in 0..length {
                    let Some(Value::Array(pair)) = pairs.get(&index.to_string()) else {
                        return Err(JsError::runtime(
                            "Headers initializer entries must be pairs",
                        ));
                    };
                    let name = pair
                        .get("0")
                        .ok_or_else(|| JsError::runtime("Header pair requires a name"))?
                        .to_string();
                    let value = pair
                        .get("1")
                        .ok_or_else(|| JsError::runtime("Header pair requires a value"))?
                        .to_string();
                    header_result(headers.append_str(&name, &value), guard)?;
                }
            }
            Value::Object(object) => {
                if let Some(source) = object.internal::<Mutex<HeaderList>>() {
                    for (name, value) in source.lock().unwrap().iter() {
                        header_result(headers.append_str(name.as_str(), &value), guard)?;
                    }
                    return Ok(headers);
                }
                for name in object.keys() {
                    if let Some(value) = object.get(&name) {
                        header_result(headers.append_str(&name, &value.to_string()), guard)?;
                    }
                }
            }
            _ => {
                return Err(JsError::runtime(
                    "Headers initializer must be an object or sequence",
                ));
            }
        }
    }
    Ok(headers)
}

/// Wraps a header list shared with its owning Response, if any.
pub(crate) fn wrap(headers: Arc<Mutex<HeaderList>>) -> Object {
    let object = Object::new();
    object.set_internal(Arc::clone(&headers));
    for (method, operation) in [
        ("append", 0),
        ("set", 1),
        ("delete", 2),
        ("has", 3),
        ("get", 4),
    ] {
        let headers = headers.clone();
        object.set_method(
            method,
            Arc::new(move |args| {
                let name = args
                    .first()
                    .ok_or_else(|| JsError::runtime(format!("Headers.{method}() requires a name")))?
                    .to_string();
                match operation {
                    0 | 1 => {
                        let value = args
                            .get(1)
                            .ok_or_else(|| {
                                JsError::runtime(format!("Headers.{method}() requires a value"))
                            })?
                            .to_string();
                        let mut headers = headers.lock().unwrap();
                        let result = if operation == 0 {
                            headers.append_str(&name, &value)
                        } else {
                            headers.set_str(&name, &value)
                        };
                        header_result(result, headers.guard())?;
                        Ok(Value::Undefined)
                    }
                    2 => {
                        let mut headers = headers.lock().unwrap();
                        let result = headers.delete(&name);
                        header_result(result, headers.guard())?;
                        Ok(Value::Undefined)
                    }
                    3 => Ok(Value::Boolean(headers.lock().unwrap().has(&name))),
                    _ => Ok(headers
                        .lock()
                        .unwrap()
                        .get(&name)
                        .map_or(Value::Null, Value::String)),
                }
            }),
        );
    }
    let headers_for_entries = headers;
    let for_each_this = object.downgrade();
    object.set_method(
        "forEach",
        Arc::new(move |args| {
            let Some(Value::Function(callback)) = args.first() else {
                return Err(JsError::runtime("Headers.forEach() requires a callback"));
            };
            let entries = headers_for_entries
                .lock()
                .unwrap()
                .iter()
                .collect::<Vec<_>>();
            for (name, value) in entries {
                callback.call(&[
                    Value::String(value),
                    Value::String(name.to_string()),
                    for_each_this
                        .upgrade()
                        .map_or(Value::Undefined, Value::Object),
                ])?;
            }
            Ok(Value::Undefined)
        }),
    );
    crate::interfaces::adopt(&object, &crate::interfaces::shared_prototype("Headers"));
    object
}

/// Registers the JavaScript `Headers` global and its `window` alias.
pub(crate) fn register(realm: &mut Realm, window: &Object) -> JsResult<()> {
    let constructor = Function::from_host_constructor(
        "Headers",
        Arc::new(|_| Err(JsError::runtime("Headers constructor requires 'new'"))),
        Arc::new(build),
    );
    let prototype = crate::interfaces::shared_prototype("Headers");
    crate::interfaces::attach(&constructor, &prototype);
    crate::interfaces::declare_methods(
        &prototype,
        &[
            "append", "delete", "get", "has", "set", "forEach", "entries", "keys", "values",
        ],
    );
    window.set_read_only("Headers", Value::Function(constructor.clone()));
    realm.register_global_value("Headers", Value::Function(constructor))
}
