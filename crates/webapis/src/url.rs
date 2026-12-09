//! The WHATWG `URL` and `URLSearchParams` interfaces.
//!
//! `URL` instances keep a parsed [`net::Url`]; their attributes (`href`,
//! `protocol`, `host`, `hostname`, `port`, `pathname`, `search`, `hash`,
//! `username`, `password`, `origin`, `searchParams`) are accessors on
//! `URL.prototype`, and setters re-serialize the URL. `searchParams` is a
//! live `URLSearchParams` whose changes update the URL's query, and setting
//! `search` or `href` refreshes it.
//!
//! `URLSearchParams` accepts a query string (with or without `?`), a
//! sequence of pairs, a record object, or another `URLSearchParams`, and
//! implements `append`, `delete`, `get`, `getAll`, `has`, `set`, `sort`,
//! `toString`, `forEach`, `keys`, `values`, `entries`, iteration, and
//! `size`, using `application/x-www-form-urlencoded` serialization.
//!
//! Limitations: setters that the URL parser rejects (for example a port on
//! a `file:` URL) are ignored silently, as browsers do, and
//! `URL.createObjectURL()` returns a `blob:` URL that cannot be fetched.

use std::sync::{Arc, Mutex, Weak};

use js::{Function, JsError, JsResult, Object, Realm, Value};
use net::Url;

use crate::interfaces;

/// The state behind one `URL` object.
struct UrlState {
    url: Mutex<Url>,
    /// The `searchParams` object, created with the URL.
    params: Mutex<Option<Object>>,
}

/// The state behind one `URLSearchParams` object.
struct ParamsState {
    entries: Mutex<Vec<(String, String)>>,
    /// The URL whose query these parameters mirror, if any.
    owner: Mutex<Option<Weak<UrlState>>>,
}

impl ParamsState {
    /// Writes the entries back to the owning URL's query.
    fn update_owner(&self) {
        let Some(owner) = self.owner.lock().unwrap().as_ref().and_then(Weak::upgrade) else {
            return;
        };
        let query = serialize(&self.entries.lock().unwrap());
        owner
            .url
            .lock()
            .unwrap()
            .set_query((!query.is_empty()).then_some(query.as_str()));
    }
}

fn type_error(message: &str) -> JsError {
    JsError::thrown(interfaces::type_error(message))
}

/// Percent-decodes `input` as `application/x-www-form-urlencoded`.
fn decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => output.push(b' '),
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3])
                    .ok()
                    .and_then(|hex| u8::from_str_radix(hex, 16).ok());
                match hex {
                    Some(byte) => {
                        output.push(byte);
                        index += 2;
                    }
                    None => output.push(b'%'),
                }
            }
            byte => output.push(byte),
        }
        index += 1;
    }
    String::from_utf8_lossy(&output).into_owned()
}

/// Percent-encodes `input` as `application/x-www-form-urlencoded`.
fn encode(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'*' | b'-' | b'.' | b'_') {
            output.push(char::from(byte));
        } else if byte == b' ' {
            output.push('+');
        } else {
            output.push_str(&format!("%{byte:02X}"));
        }
    }
    output
}

/// Parses a query string (without a leading `?`) into name-value pairs.
fn parse_query(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let (name, value) = part.split_once('=').unwrap_or((part, ""));
            (decode(name), decode(value))
        })
        .collect()
}

fn serialize(entries: &[(String, String)]) -> String {
    entries
        .iter()
        .map(|(name, value)| format!("{}={}", encode(name), encode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Reads the elements of an array-like value.
fn list_items(list: &Object) -> Vec<Value> {
    let length = match list.get("length") {
        Some(Value::Number(length)) if length >= 0.0 => length as usize,
        _ => 0,
    };
    (0..length)
        .map(|index| list.get(&index.to_string()).unwrap_or(Value::Undefined))
        .collect()
}

fn this_url() -> JsResult<Arc<UrlState>> {
    match js::runtime::host_this() {
        Value::Object(object) => object.internal::<UrlState>(),
        _ => None,
    }
    .ok_or_else(|| type_error("Illegal invocation"))
}

fn this_params() -> JsResult<Arc<ParamsState>> {
    match js::runtime::host_this() {
        Value::Object(object) => object.internal::<ParamsState>(),
        _ => None,
    }
    .ok_or_else(|| type_error("Illegal invocation"))
}

/// The urlencoded serialization of `object` when it is a `URLSearchParams`,
/// used as a request body.
pub(crate) fn encode_search_params(object: &Object) -> Option<String> {
    let state = object.internal::<ParamsState>()?;
    let entries = state.entries.lock().unwrap();
    Some(serialize(&entries))
}

/// The `URLSearchParams` entries for a constructor argument.
fn initial_entries(init: Option<&Value>) -> JsResult<Vec<(String, String)>> {
    Ok(match init {
        None | Some(Value::Undefined | Value::Null) => Vec::new(),
        Some(Value::Object(object)) if crate::form_data::string_entries(object).is_some() => {
            crate::form_data::string_entries(object).unwrap_or_default()
        }
        Some(Value::Object(object)) if object.internal::<ParamsState>().is_some() => object
            .internal::<ParamsState>()
            .map(|state| state.entries.lock().unwrap().clone())
            .unwrap_or_default(),
        Some(Value::Array(list)) => {
            let mut entries = Vec::new();
            for pair in list_items(list) {
                let (Value::Array(pair) | Value::Object(pair)) = pair else {
                    return Err(type_error(
                        "URLSearchParams: each pair must be a sequence of two strings",
                    ));
                };
                let items = list_items(&pair);
                let [name, value] = items.as_slice() else {
                    return Err(type_error(
                        "URLSearchParams: each pair must have exactly two items",
                    ));
                };
                entries.push((name.to_string(), value.to_string()));
            }
            entries
        }
        Some(Value::Object(record)) => record
            .enumerable_keys()
            .into_iter()
            .filter(|key| !key.starts_with("@@"))
            .map(|key| {
                let value = record.get(&key).unwrap_or(Value::Undefined).to_string();
                (key, value)
            })
            .collect(),
        Some(value) => {
            let text = value.to_string();
            parse_query(text.strip_prefix('?').unwrap_or(&text))
        }
    })
}

/// An iterator object over `items`, as `entries()`/`keys()`/`values()`
/// return.
fn iterator(items: Vec<Value>) -> Value {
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
    interfaces::array(vec![
        Value::String(name.to_owned()),
        Value::String(value.to_owned()),
    ])
}

/// The process-wide `URLSearchParams.prototype`.
fn params_prototype() -> Object {
    static PROTOTYPE: std::sync::OnceLock<Object> = std::sync::OnceLock::new();
    PROTOTYPE.get_or_init(build_params_prototype).clone()
}

fn build_params_prototype() -> Object {
    let prototype = Object::new();
    prototype.set_method(
        "append",
        Arc::new(|arguments| {
            let state = this_params()?;
            let [name, value, ..] = arguments else {
                return Err(type_error("URLSearchParams.append requires 2 arguments"));
            };
            state
                .entries
                .lock()
                .unwrap()
                .push((name.to_string(), value.to_string()));
            state.update_owner();
            Ok(Value::Undefined)
        }),
    );
    prototype.set_method(
        "delete",
        Arc::new(|arguments| {
            let state = this_params()?;
            let name = arguments.first().map(Value::to_string).unwrap_or_default();
            let value = match arguments.get(1) {
                None | Some(Value::Undefined) => None,
                Some(value) => Some(value.to_string()),
            };
            state.entries.lock().unwrap().retain(|(key, entry_value)| {
                *key != name || value.as_ref().is_some_and(|value| value != entry_value)
            });
            state.update_owner();
            Ok(Value::Undefined)
        }),
    );
    prototype.set_method(
        "get",
        Arc::new(|arguments| {
            let state = this_params()?;
            let name = arguments.first().map(Value::to_string).unwrap_or_default();
            Ok(state
                .entries
                .lock()
                .unwrap()
                .iter()
                .find(|(key, _)| *key == name)
                .map_or(Value::Null, |(_, value)| Value::String(value.clone())))
        }),
    );
    prototype.set_method(
        "getAll",
        Arc::new(|arguments| {
            let state = this_params()?;
            let name = arguments.first().map(Value::to_string).unwrap_or_default();
            Ok(interfaces::array(
                state
                    .entries
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(key, _)| *key == name)
                    .map(|(_, value)| Value::String(value.clone()))
                    .collect(),
            ))
        }),
    );
    prototype.set_method(
        "has",
        Arc::new(|arguments| {
            let state = this_params()?;
            let name = arguments.first().map(Value::to_string).unwrap_or_default();
            let value = match arguments.get(1) {
                None | Some(Value::Undefined) => None,
                Some(value) => Some(value.to_string()),
            };
            Ok(Value::Boolean(state.entries.lock().unwrap().iter().any(
                |(key, entry_value)| {
                    *key == name && value.as_ref().is_none_or(|value| value == entry_value)
                },
            )))
        }),
    );
    prototype.set_method(
        "set",
        Arc::new(|arguments| {
            let state = this_params()?;
            let [name, value, ..] = arguments else {
                return Err(type_error("URLSearchParams.set requires 2 arguments"));
            };
            let (name, value) = (name.to_string(), value.to_string());
            {
                let mut entries = state.entries.lock().unwrap();
                match entries.iter().position(|(key, _)| *key == name) {
                    Some(first) => {
                        entries[first].1 = value;
                        let mut index = 0;
                        entries.retain(|(key, _)| {
                            let keep = index <= first || *key != name;
                            index += 1;
                            keep
                        });
                    }
                    None => entries.push((name, value)),
                }
            }
            state.update_owner();
            Ok(Value::Undefined)
        }),
    );
    prototype.set_method(
        "sort",
        Arc::new(|_| {
            let state = this_params()?;
            state
                .entries
                .lock()
                .unwrap()
                .sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
            state.update_owner();
            Ok(Value::Undefined)
        }),
    );
    prototype.set_method(
        "toString",
        Arc::new(|_| {
            let state = this_params()?;
            Ok(Value::String(serialize(&state.entries.lock().unwrap())))
        }),
    );
    prototype.set_method(
        "forEach",
        Arc::new(|arguments| {
            let state = this_params()?;
            let Some(Value::Function(callback)) = arguments.first() else {
                return Err(type_error("URLSearchParams.forEach requires a callback"));
            };
            let this = js::runtime::host_this();
            let receiver = arguments.get(1).cloned().unwrap_or(Value::Undefined);
            let entries = state.entries.lock().unwrap().clone();
            for (name, value) in entries {
                callback.call_with_this(
                    receiver.clone(),
                    &[Value::String(value), Value::String(name), this.clone()],
                )?;
            }
            Ok(Value::Undefined)
        }),
    );
    for (name, kind) in [("entries", 0_u8), ("keys", 1), ("values", 2)] {
        let method: js::HostFunction = Arc::new(move |_| {
            let state = this_params()?;
            let entries = state.entries.lock().unwrap().clone();
            Ok(iterator(
                entries
                    .iter()
                    .map(|(name, value)| match kind {
                        0 => pair(name, value),
                        1 => Value::String(name.clone()),
                        _ => Value::String(value.clone()),
                    })
                    .collect(),
            ))
        });
        prototype.set_method(name, Arc::clone(&method));
        if name == "entries" {
            prototype.set_method("@@iterator", method);
        }
    }
    prototype.define_receiver_accessor(
        "size",
        Some(Function::from_host(
            "size",
            Arc::new(|_| {
                let state = this_params()?;
                Ok(Value::Number(state.entries.lock().unwrap().len() as f64))
            }),
        )),
        None,
    );
    prototype.set("@@toStringTag", Value::String("URLSearchParams".into()));
    prototype.set_enumerable("@@toStringTag", false);
    prototype
}

/// Creates a `URLSearchParams` object holding `entries`.
fn new_params(entries: Vec<(String, String)>, owner: Option<Weak<UrlState>>) -> Object {
    let object = Object::with_prototype(Some(params_prototype()));
    object.set_internal(Arc::new(ParamsState {
        entries: Mutex::new(entries),
        owner: Mutex::new(owner),
    }));
    object
}

/// Rebuilds the `searchParams` entries of a URL from its query.
fn refresh_params(state: &UrlState) {
    let query = state.url.lock().unwrap().query().unwrap_or("").to_owned();
    if let Some(params) = state.params.lock().unwrap().as_ref()
        && let Some(params) = params.internal::<ParamsState>()
    {
        *params.entries.lock().unwrap() = parse_query(&query);
    }
}

type Getter = fn(&Url) -> String;
type Setter = fn(&mut Url, &str);

fn host(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

/// `URL` attributes: name, getter, and setter (if writable).
const ATTRIBUTES: &[(&str, Getter, Option<Setter>)] = &[
    ("href", |url| url.as_str().to_owned(), None),
    ("origin", |url| url.origin().ascii_serialization(), None),
    (
        "protocol",
        |url| format!("{}:", url.scheme()),
        Some(|url, value| {
            let scheme = value.split(':').next().unwrap_or_default();
            let _ = url.set_scheme(scheme);
        }),
    ),
    (
        "username",
        |url| url.username().to_owned(),
        Some(|url, value| {
            let _ = url.set_username(value);
        }),
    ),
    (
        "password",
        |url| url.password().unwrap_or_default().to_owned(),
        Some(|url, value| {
            let _ = url.set_password((!value.is_empty()).then_some(value));
        }),
    ),
    (
        "host",
        host,
        Some(|url, value| {
            let (name, port) = match value.rsplit_once(':') {
                Some((name, port)) if port.chars().all(|c| c.is_ascii_digit()) => {
                    (name, port.parse().ok())
                }
                _ => (value, None),
            };
            if url.set_host(Some(name)).is_ok() && port.is_some() {
                let _ = url.set_port(port);
            }
        }),
    ),
    (
        "hostname",
        |url| url.host_str().unwrap_or_default().to_owned(),
        Some(|url, value| {
            let _ = url.set_host(Some(value));
        }),
    ),
    (
        "port",
        |url| url.port().map(|port| port.to_string()).unwrap_or_default(),
        Some(|url, value| {
            if value.is_empty() {
                let _ = url.set_port(None);
            } else if let Ok(port) = value.parse() {
                let _ = url.set_port(Some(port));
            }
        }),
    ),
    (
        "pathname",
        |url| url.path().to_owned(),
        Some(|url, value| {
            if !url.cannot_be_a_base() {
                url.set_path(value);
            }
        }),
    ),
    (
        "search",
        |url| match url.query() {
            Some(query) if !query.is_empty() => format!("?{query}"),
            _ => String::new(),
        },
        Some(|url, value| {
            let value = value.strip_prefix('?').unwrap_or(value);
            url.set_query((!value.is_empty()).then_some(value));
        }),
    ),
    (
        "hash",
        |url| match url.fragment() {
            Some(fragment) if !fragment.is_empty() => format!("#{fragment}"),
            _ => String::new(),
        },
        Some(|url, value| {
            let value = value.strip_prefix('#').unwrap_or(value);
            url.set_fragment((!value.is_empty()).then_some(value));
        }),
    ),
];

/// The process-wide `URL.prototype`.
fn url_prototype() -> Object {
    static PROTOTYPE: std::sync::OnceLock<Object> = std::sync::OnceLock::new();
    PROTOTYPE.get_or_init(build_url_prototype).clone()
}

fn build_url_prototype() -> Object {
    let prototype = Object::new();
    for &(name, getter, setter) in ATTRIBUTES {
        let get = Function::from_host(
            name,
            Arc::new(move |_| {
                let state = this_url()?;
                Ok(Value::String(getter(&state.url.lock().unwrap())))
            }),
        );
        let set = if name == "href" {
            Some(Function::from_host(
                name,
                Arc::new(|arguments| {
                    let state = this_url()?;
                    let href = arguments.first().map(Value::to_string).unwrap_or_default();
                    let parsed = Url::parse(&href)
                        .map_err(|error| type_error(&format!("Invalid URL: {error}")))?;
                    *state.url.lock().unwrap() = parsed;
                    refresh_params(&state);
                    Ok(Value::Undefined)
                }),
            ))
        } else {
            setter.map(|setter| {
                Function::from_host(
                    name,
                    Arc::new(move |arguments| {
                        let state = this_url()?;
                        let value = arguments.first().map(Value::to_string).unwrap_or_default();
                        setter(&mut state.url.lock().unwrap(), &value);
                        if name == "search" {
                            refresh_params(&state);
                        }
                        Ok(Value::Undefined)
                    }),
                )
            })
        };
        prototype.define_receiver_accessor(name, Some(get), set);
    }
    prototype.define_receiver_accessor(
        "searchParams",
        Some(Function::from_host(
            "searchParams",
            Arc::new(|_| {
                let state = this_url()?;
                let params = state.params.lock().unwrap().clone();
                Ok(params.map_or(Value::Null, Value::Object))
            }),
        )),
        None,
    );
    for name in ["toString", "toJSON"] {
        prototype.set_method(
            name,
            Arc::new(|_| {
                let state = this_url()?;
                Ok(Value::String(state.url.lock().unwrap().as_str().to_owned()))
            }),
        );
    }
    prototype.set("@@toStringTag", Value::String("URL".into()));
    prototype.set_enumerable("@@toStringTag", false);
    prototype
}

/// Parses `input` against an optional `base`, as `new URL(input, base)`.
fn parse(input: &Value, base: Option<&Value>) -> Result<Url, String> {
    let input = input.to_string();
    match base {
        None | Some(Value::Undefined) => Url::parse(&input).map_err(|error| error.to_string()),
        Some(base) => Url::parse(&base.to_string())
            .and_then(|base| base.join(&input))
            .map_err(|error| error.to_string()),
    }
}

/// Creates a `URL` object for `url`.
fn new_url(url: Url) -> Object {
    let object = Object::with_prototype(Some(url_prototype()));
    let query = url.query().unwrap_or("").to_owned();
    let state = Arc::new(UrlState {
        url: Mutex::new(url),
        params: Mutex::new(None),
    });
    let params = new_params(parse_query(&query), Some(Arc::downgrade(&state)));
    *state.params.lock().unwrap() = Some(params);
    object.set_internal(state);
    object
}

/// Registers `URL` and `URLSearchParams` as realm globals and `window`
/// properties.
pub(crate) fn register(realm: &mut Realm) -> JsResult<()> {
    let url_constructor = Function::from_host_constructor(
        "URL",
        Arc::new(|_| {
            Err(type_error(
                "Failed to construct 'URL': Please use the 'new' operator",
            ))
        }),
        Arc::new(|arguments| {
            let input = arguments
                .first()
                .ok_or_else(|| type_error("URL requires an input"))?;
            let url = parse(input, arguments.get(1))
                .map_err(|error| type_error(&format!("Invalid URL: {error}")))?;
            Ok(Value::Object(new_url(url)))
        }),
    );
    interfaces::attach(&url_constructor, &url_prototype());
    url_constructor.set_own_property(
        "canParse",
        Value::Function(Function::from_host(
            "canParse",
            Arc::new(|arguments| {
                let input = arguments.first().cloned().unwrap_or(Value::Undefined);
                Ok(Value::Boolean(parse(&input, arguments.get(1)).is_ok()))
            }),
        )),
    );
    url_constructor.set_own_property(
        "parse",
        Value::Function(Function::from_host(
            "parse",
            Arc::new(|arguments| {
                let input = arguments.first().cloned().unwrap_or(Value::Undefined);
                Ok(parse(&input, arguments.get(1))
                    .map_or(Value::Null, |url| Value::Object(new_url(url))))
            }),
        )),
    );
    let next_blob = Arc::new(Mutex::new(0_u64));
    url_constructor.set_own_property(
        "createObjectURL",
        Value::Function(Function::from_host(
            "createObjectURL",
            Arc::new(move |_| {
                let mut next = next_blob.lock().unwrap();
                *next += 1;
                Ok(Value::String(format!("blob:null/{:08x}", *next)))
            }),
        )),
    );
    url_constructor.set_own_property(
        "revokeObjectURL",
        Value::Function(Function::from_host(
            "revokeObjectURL",
            Arc::new(|_| Ok(Value::Undefined)),
        )),
    );
    let params_constructor = Function::from_host_constructor(
        "URLSearchParams",
        Arc::new(|_| {
            Err(type_error(
                "Failed to construct 'URLSearchParams': Please use the 'new' operator",
            ))
        }),
        Arc::new(|arguments| {
            Ok(Value::Object(new_params(
                initial_entries(arguments.first())?,
                None,
            )))
        }),
    );
    interfaces::attach(&params_constructor, &params_prototype());
    interfaces::expose(realm, "URL", Value::Function(url_constructor))?;
    interfaces::expose(
        realm,
        "URLSearchParams",
        Value::Function(params_constructor),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use js::{Realm, Value};

    fn eval(source: &str) -> Value {
        let mut realm = Realm::new();
        super::register(&mut realm).unwrap();
        realm.evaluate_script(source).unwrap()
    }

    #[test]
    fn url_attributes_read_and_write() {
        assert_eq!(
            eval(
                "var u = new URL('/a/b?x=1&y=two#frag', 'https://user@example.com:8080/base');\
                 var parts = [u.href, u.origin, u.host, u.hostname, u.port, u.pathname, u.search,\
                              u.hash, u.username, u instanceof URL, String(u)];\
                 u.pathname = '/c'; u.hash = ''; u.searchParams.append('z', 'a b');\
                 parts.concat([u.href, u.searchParams.get('y'), JSON.stringify({u: u})]).join('|')"
            ),
            Value::String(
                "https://user@example.com:8080/a/b?x=1&y=two#frag|https://example.com:8080|\
                 example.com:8080|example.com|8080|/a/b|?x=1&y=two|#frag|user|true|\
                 https://user@example.com:8080/a/b?x=1&y=two#frag|\
                 https://user@example.com:8080/c?x=1&y=two&z=a+b|two|\
                 {\"u\":\"https://user@example.com:8080/c?x=1&y=two&z=a+b\"}"
                    .into()
            )
        );
        assert_eq!(
            eval(
                "var u = new URL('https://e.test/?q=1'); u.search = '?q=2&r=3';\
                 [u.searchParams.get('q'), u.searchParams.size, URL.canParse('nope'),\
                  URL.parse('https://x.test/').host].join()"
            ),
            Value::String("2,2,false,x.test".into())
        );
    }

    #[test]
    fn search_params_construct_and_iterate() {
        assert_eq!(
            eval(
                "var p = new URLSearchParams('?b=2&a=1&b=3');\
                 var q = new URLSearchParams([['k', 'v'], ['k', 'w']]);\
                 var r = new URLSearchParams({x: '1', y: 'a&b'});\
                 var seen = []; p.forEach(function (v, k) { seen.push(k + v); });\
                 var keys = [...p.keys()].join(''); p.sort(); p.set('b', '9'); p.delete('a');\
                 [seen.join(''), keys, p.toString(), p.getAll('b').length, q.getAll('k').join(''),\
                  r.toString(), p.has('b', '9'), [...new URLSearchParams('m=1')][0].join('=')].join('|')"
            ),
            Value::String("b2a1b3|bab|b=9|1|vw|x=1&y=a%26b|true|m=1".into())
        );
    }
}
