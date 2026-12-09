//! `Map`, `Set`, `WeakMap`, and `WeakSet`.
//!
//! Each collection is an object inheriting from its constructor's
//! `prototype`, whose methods (`get`, `set`, `has`, `delete`, `clear`,
//! `add`, `forEach`, `keys`, `values`, `entries`, `Symbol.iterator`, and the
//! `size` getter) operate on native state attached to the receiver, so
//! polyfills can inspect and patch `Map.prototype`.
//!
//! Limitations: keys are compared with `SameValueZero` by a linear scan, so
//! large collections are slow. Iterators walk a snapshot taken when they are
//! created, so entries added during iteration are not visited. Weak
//! collections hold their keys strongly (there is no garbage collector) and
//! do not reject primitive keys.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use super::array_methods::{
    IteratorKind, array_from_values, array_iterator, iterable_values, same_value_zero,
};
use super::intrinsics::{call_function, get_value_property, type_error};
use super::{Function, Object, host_this};
use crate::{HostFunction, JsResult, Value};

/// The native entries of one collection, in insertion order. Sets store
/// each value as both key and value.
#[derive(Default)]
struct Entries(Mutex<Vec<(Value, Value)>>);

/// Which collection a constructor builds.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Map,
    Set,
    WeakMap,
    WeakSet,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Map => "Map",
            Kind::Set => "Set",
            Kind::WeakMap => "WeakMap",
            Kind::WeakSet => "WeakSet",
        }
    }

    fn is_set(self) -> bool {
        matches!(self, Kind::Set | Kind::WeakSet)
    }
}

fn entries_of(method: &str) -> JsResult<(Value, Arc<Entries>)> {
    let this = host_this();
    let entries = match &this {
        Value::Object(object) => object.internal::<Entries>(),
        _ => None,
    };
    match entries {
        Some(entries) => Ok((this, entries)),
        None => Err(type_error(&format!(
            "Method {method} called on incompatible receiver"
        ))),
    }
}

fn argument(args: &[Value], index: usize) -> Value {
    args.get(index).cloned().unwrap_or(Value::Undefined)
}

fn insert(entries: &Entries, key: Value, value: Value) {
    // `-0` keys are normalized to `+0`, as `Map.prototype.set` requires.
    let key = match key {
        Value::Number(number) => Value::Number(number + 0.0),
        other => other,
    };
    let mut entries = entries.0.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, current)) = entries
        .iter_mut()
        .find(|(current, _)| same_value_zero(current, &key))
    {
        *current = value;
    } else {
        entries.push((key, value));
    }
}

fn snapshot(entries: &Entries) -> Vec<(Value, Value)> {
    entries
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

fn install_prototype(prototype: &Object, kind: Kind) {
    let method = |name: &str, length: usize, body: HostFunction| {
        let function = Function::from_host(name, body);
        function.set_own("length", Value::Number(length as f64));
        prototype.set(name, Value::Function(function));
        prototype.set_enumerable(name, false);
    };
    prototype.set("@@toStringTag", Value::String(kind.name().into()));
    prototype.set_enumerable("@@toStringTag", false);
    method(
        "has",
        1,
        Arc::new(|args| {
            let (_, entries) = entries_of("has")?;
            let key = argument(args, 0);
            Ok(Value::Boolean(
                snapshot(&entries)
                    .iter()
                    .any(|(current, _)| same_value_zero(current, &key)),
            ))
        }),
    );
    method(
        "delete",
        1,
        Arc::new(|args| {
            let (_, entries) = entries_of("delete")?;
            let key = argument(args, 0);
            let mut entries = entries.0.lock().unwrap_or_else(PoisonError::into_inner);
            let before = entries.len();
            entries.retain(|(current, _)| !same_value_zero(current, &key));
            Ok(Value::Boolean(before != entries.len()))
        }),
    );
    if kind.is_set() {
        method(
            "add",
            1,
            Arc::new(|args| {
                let (this, entries) = entries_of("add")?;
                let value = argument(args, 0);
                insert(&entries, value.clone(), value);
                Ok(this)
            }),
        );
    } else {
        method(
            "get",
            1,
            Arc::new(|args| {
                let (_, entries) = entries_of("get")?;
                let key = argument(args, 0);
                Ok(snapshot(&entries)
                    .into_iter()
                    .find(|(current, _)| same_value_zero(current, &key))
                    .map(|(_, value)| value)
                    .unwrap_or(Value::Undefined))
            }),
        );
        method(
            "set",
            2,
            Arc::new(|args| {
                let (this, entries) = entries_of("set")?;
                insert(&entries, argument(args, 0), argument(args, 1));
                Ok(this)
            }),
        );
    }
    if matches!(kind, Kind::WeakMap | Kind::WeakSet) {
        return;
    }
    method(
        "clear",
        0,
        Arc::new(|_| {
            let (_, entries) = entries_of("clear")?;
            entries
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clear();
            Ok(Value::Undefined)
        }),
    );
    method(
        "forEach",
        1,
        Arc::new(|args| {
            let (this, entries) = entries_of("forEach")?;
            let Value::Function(callback) = argument(args, 0) else {
                return Err(type_error("forEach callback is not a function"));
            };
            let receiver = argument(args, 1);
            for (key, value) in snapshot(&entries) {
                call_function(&callback, receiver.clone(), &[value, key, this.clone()])?;
            }
            Ok(Value::Undefined)
        }),
    );
    let iterator = |part: u8| -> HostFunction {
        Arc::new(move |_| {
            let (_, entries) = entries_of("iterator")?;
            let items: Vec<Value> = snapshot(&entries)
                .into_iter()
                .map(|(key, value)| match part {
                    0 => key,
                    1 => value,
                    _ => array_from_values(vec![key, value]),
                })
                .collect();
            Ok(array_iterator(
                array_from_values(items),
                IteratorKind::Values,
            ))
        })
    };
    method("keys", 0, iterator(if kind.is_set() { 1 } else { 0 }));
    method("values", 0, iterator(1));
    method("entries", 0, iterator(2));
    let default = prototype
        .get_own(if kind.is_set() { "values" } else { "entries" })
        .unwrap_or(Value::Undefined);
    prototype.set("@@iterator", default);
    prototype.set_enumerable("@@iterator", false);
    let size = Function::from_host(
        "get size",
        Arc::new(|_| {
            let (_, entries) = entries_of("size")?;
            Ok(Value::Number(
                entries
                    .0
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .len() as f64,
            ))
        }),
    );
    prototype.replace_with_script_accessor("size", Some(size), None);
    prototype.set_enumerable("size", false);
}

fn build_constructor(kind: Kind) -> Function {
    let prototype = Object::new();
    install_prototype(&prototype, kind);
    let construct_prototype = prototype.clone();
    let name = kind.name();
    let constructor = Function::from_host_constructor(
        name,
        Arc::new(move |_| Err(type_error(&format!("Constructor {name} requires 'new'")))),
        Arc::new(move |args| {
            let object = Object::with_prototype(Some(construct_prototype.clone()));
            let entries = Arc::new(Entries::default());
            object.set_internal(Arc::clone(&entries));
            let source = argument(args, 0);
            if !matches!(source, Value::Undefined | Value::Null) {
                for item in iterable_values(&source)? {
                    if kind.is_set() {
                        insert(&entries, item.clone(), item);
                    } else {
                        let key = get_value_property(&item, "0")?;
                        let value = get_value_property(&item, "1")?;
                        insert(&entries, key, value);
                    }
                }
            }
            Ok(Value::Object(object))
        }),
    );
    constructor.set_own("length", Value::Number(0.0));
    constructor.set_own("prototype", Value::Object(prototype.clone()));
    prototype.set("constructor", Value::Function(constructor.clone()));
    prototype.set_enumerable("constructor", false);
    constructor
}

/// The shared constructor for the collection global `name` (`Map`, `Set`,
/// `WeakMap`, or `WeakSet`).
pub(crate) fn constructor(name: &str) -> Option<Function> {
    static MAP: OnceLock<Function> = OnceLock::new();
    static SET: OnceLock<Function> = OnceLock::new();
    static WEAK_MAP: OnceLock<Function> = OnceLock::new();
    static WEAK_SET: OnceLock<Function> = OnceLock::new();
    let (slot, kind) = match name {
        "Map" => (&MAP, Kind::Map),
        "Set" => (&SET, Kind::Set),
        "WeakMap" => (&WEAK_MAP, Kind::WeakMap),
        "WeakSet" => (&WEAK_SET, Kind::WeakSet),
        _ => return None,
    };
    Some(slot.get_or_init(|| build_constructor(kind)).clone())
}
