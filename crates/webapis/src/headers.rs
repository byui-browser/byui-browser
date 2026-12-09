//! JavaScript binding for the Fetch `Headers` collection.

use std::sync::{Arc, Mutex};

use js::{Function, JsError, JsResult, Object, Realm, Value};
use net::{HeaderGuard, Headers as HeaderList, RequestError};

pub(crate) fn iterator(items: Vec<Value>) -> Value {
    let iterator = Object::new();
    let position = Arc::new(Mutex::new(0_usize));
    iterator.set_method(
        "next",
        Arc::new(move |_| {
            let mut position = position.lock().unwrap();
            let result = Object::new();
            match items.get(*position) {
                Some(value) => {
                    result.set("value", value.clone());
                    result.set("done", Value::Boolean(false));
                    *position += 1;
                }
                None => {
                    result.set("value", Value::Undefined);
                    result.set("done", Value::Boolean(true));
                }
            }
            Ok(Value::Object(result))
        }),
    );
    let this_iterator = iterator.downgrade();
    iterator.set_method(
        "@@iterator",
        Arc::new(move |_| {
            Ok(this_iterator
                .upgrade()
                .map_or(Value::Undefined, Value::Object))
        }),
    );
    Value::Object(iterator)
}

fn pair(name: &str, value: &str) -> Value {
    crate::interfaces::array(vec![
        Value::String(name.to_owned()),
        Value::String(value.to_owned()),
    ])
}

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
                    3 => {
                        net::HeaderName::try_from(name.as_str())
                            .map_err(|_| JsError::runtime("TypeError: invalid header name"))?;
                        Ok(Value::Boolean(headers.lock().unwrap().has(&name)))
                    }
                    _ => {
                        net::HeaderName::try_from(name.as_str())
                            .map_err(|_| JsError::runtime("TypeError: invalid header name"))?;
                        Ok(headers
                            .lock()
                            .unwrap()
                            .get(&name)
                            .map_or(Value::Null, Value::String))
                    }
                }
            }),
        );
    }
    let headers_for_entries = headers;
    let get_set_cookie_headers = Arc::clone(&headers_for_entries);
    object.set_method(
        "getSetCookie",
        Arc::new(move |_| {
            Ok(crate::interfaces::array(
                get_set_cookie_headers
                    .lock()
                    .unwrap()
                    .get_set_cookie()
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            ))
        }),
    );
    let for_each_this = object.downgrade();
    object.set_method(
        "forEach",
        Arc::new(move |args| {
            let Some(Value::Function(callback)) = args.first() else {
                return Err(JsError::runtime("Headers.forEach() requires a callback"));
            };
            let this_arg = args.get(1).cloned().unwrap_or(Value::Undefined);
            let entries = headers_for_entries
                .lock()
                .unwrap()
                .iter()
                .collect::<Vec<_>>();
            for (name, value) in entries {
                callback.call_with_this(
                    this_arg.clone(),
                    &[
                        Value::String(value),
                        Value::String(name.to_string()),
                        for_each_this
                            .upgrade()
                            .map_or(Value::Undefined, Value::Object),
                    ],
                )?;
            }
            Ok(Value::Undefined)
        }),
    );
    for (name, kind) in [("entries", 0_u8), ("keys", 1), ("values", 2)] {
        let headers = object
            .internal::<Mutex<HeaderList>>()
            .expect("Headers state was just installed");
        let method: js::HostFunction = Arc::new(move |_| {
            let entries = headers.lock().unwrap().iter().collect::<Vec<_>>();
            Ok(iterator(
                entries
                    .iter()
                    .map(|(name, value)| match kind {
                        0 => pair(name.as_str(), value),
                        1 => Value::String(name.to_string()),
                        _ => Value::String(value.clone()),
                    })
                    .collect(),
            ))
        });
        object.set_method(name, Arc::clone(&method));
        if name == "entries" {
            object.set_method("@@iterator", method);
        }
    }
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
            "append",
            "delete",
            "get",
            "getSetCookie",
            "has",
            "set",
            "forEach",
            "entries",
            "keys",
            "values",
        ],
    );
    window.set_read_only("Headers", Value::Function(constructor.clone()));
    realm.register_global_value("Headers", Value::Function(constructor))
}
