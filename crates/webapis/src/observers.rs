//! `MutationObserver`, `IntersectionObserver`, and `ResizeObserver`.
//!
//! **MutationObserver.** Each `observe()` call snapshots the observed node
//! (and its subtree when `subtree` is set): child lists, attributes, and
//! character data. At every microtask checkpoint of the Window
//! ([`crate::run_window_microtasks`]) the snapshots are compared with the
//! live document, the differences become `MutationRecord`s, and each
//! observer with records has its callback invoked with them, then the
//! snapshots are refreshed. Records therefore arrive at the first microtask
//! checkpoint after the mutating script, as in browsers. `takeRecords()`
//! runs the comparison immediately.
//!
//! Limitations of the snapshot comparison: several changes to one node
//! between two checkpoints become one `childList` record per parent (with
//! every added and removed node) and one `attributes` record per changed
//! attribute, so an attribute set and reset to the same value, or a node
//! removed and re-inserted in place, produces no record. `oldValue` is the
//! value at the previous checkpoint. Nodes added inside an observed subtree
//! are watched from the next checkpoint on.
//!
//! **IntersectionObserver.** There is no scroll position or clipping
//! information, so every observed element is reported once, shortly after
//! `observe()`, as fully intersecting (`isIntersecting: true`,
//! `intersectionRatio: 1`), with its CSS client size as its bounding
//! rectangle at the viewport origin. Later visibility changes are never
//! reported.
//!
//! **ResizeObserver.** Each observed element is reported once, shortly
//! after `observe()`, with its CSS client size. Later size changes are not
//! reported.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use html::{NodeID, NodeKind};
use js::{Function, JsError, JsResult, Object, Realm, ScriptEvaluator, Value};

use crate::document::Document;
use crate::interfaces;

type SharedDocument = Arc<Mutex<Document>>;

/// What one `observe()` call asked for.
#[derive(Clone, Default)]
struct Options {
    child_list: bool,
    attributes: bool,
    character_data: bool,
    subtree: bool,
    attribute_old_value: bool,
    character_data_old_value: bool,
    attribute_filter: Option<Vec<String>>,
}

/// The observable state of one node.
#[derive(Clone, PartialEq)]
struct NodeState {
    children: Vec<NodeID>,
    attributes: Vec<(String, String)>,
    text: Option<String>,
}

/// One observed target with its options and last snapshot.
struct Registration {
    target: NodeID,
    options: Options,
    snapshot: HashMap<NodeID, NodeState>,
}

/// The state behind one `MutationObserver` object.
struct MutationObserverState {
    callback: Function,
    registrations: Mutex<Vec<Registration>>,
}

/// Every active mutation observer of one document.
struct Registry {
    document: SharedDocument,
    evaluator: ScriptEvaluator,
    observers: Mutex<Vec<(Object, Arc<MutationObserverState>)>>,
}

/// Mutation observer registries by Window.
type Registries = Mutex<Vec<(js::WeakObject, Arc<Registry>)>>;

/// Registries by Window, so [`checkpoint`] can find them.
fn registries() -> &'static Registries {
    static REGISTRIES: std::sync::OnceLock<Registries> = std::sync::OnceLock::new();
    REGISTRIES.get_or_init(Default::default)
}

fn node_state(document: &Document, id: NodeID) -> Option<NodeState> {
    let node = document.html_document()?.get_node(id)?;
    let (attributes, text) = match node.get_kind() {
        NodeKind::Element(element) => (
            element
                .get_attributes()
                .iter()
                .map(|attribute| (attribute.get_name().clone(), attribute.get_value().clone()))
                .collect(),
            None,
        ),
        NodeKind::Text(text) | NodeKind::Comment(text) => (Vec::new(), Some(text.clone())),
        _ => (Vec::new(), None),
    };
    Some(NodeState {
        children: node.get_children().clone(),
        attributes,
        text,
    })
}

/// The current state of `target` and, with `subtree`, its descendants.
fn snapshot(document: &Document, target: NodeID, subtree: bool) -> HashMap<NodeID, NodeState> {
    let mut states = HashMap::new();
    let mut pending = vec![target];
    while let Some(id) = pending.pop() {
        let Some(state) = node_state(document, id) else {
            continue;
        };
        if subtree {
            pending.extend(state.children.iter().copied());
        }
        states.insert(id, state);
    }
    states
}

/// A record before its nodes are wrapped for scripts.
struct RawRecord {
    kind: &'static str,
    target: NodeID,
    added: Vec<NodeID>,
    removed: Vec<NodeID>,
    previous_sibling: Option<NodeID>,
    next_sibling: Option<NodeID>,
    attribute_name: Option<String>,
    old_value: Option<String>,
}

impl RawRecord {
    fn new(kind: &'static str, target: NodeID) -> Self {
        Self {
            kind,
            target,
            added: Vec::new(),
            removed: Vec::new(),
            previous_sibling: None,
            next_sibling: None,
            attribute_name: None,
            old_value: None,
        }
    }
}

/// Compares a registration's snapshot with the document, returning the
/// records and refreshing the snapshot.
fn diff(document: &Document, registration: &mut Registration) -> Vec<RawRecord> {
    let options = &registration.options;
    let mut records = Vec::new();
    let mut ids: Vec<NodeID> = registration.snapshot.keys().copied().collect();
    ids.sort_by_key(|id| id.get());
    for id in ids {
        let old = &registration.snapshot[&id];
        let Some(new) = node_state(document, id) else {
            continue;
        };
        if old == &new {
            continue;
        }
        if options.child_list && old.children != new.children {
            let mut record = RawRecord::new("childList", id);
            record.removed = old
                .children
                .iter()
                .filter(|child| !new.children.contains(child))
                .copied()
                .collect();
            record.added = new
                .children
                .iter()
                .filter(|child| !old.children.contains(child))
                .copied()
                .collect();
            if let Some(first) = record.added.first()
                && let Some(position) = new.children.iter().position(|child| child == first)
            {
                record.previous_sibling = position
                    .checked_sub(1)
                    .and_then(|index| new.children.get(index))
                    .copied();
                let last = record.added.last().copied();
                let last_position = new
                    .children
                    .iter()
                    .position(|child| Some(*child) == last)
                    .unwrap_or(position);
                record.next_sibling = new.children.get(last_position + 1).copied();
            }
            if !record.added.is_empty() || !record.removed.is_empty() {
                records.push(record);
            }
        }
        if options.attributes && old.attributes != new.attributes {
            let mut names: Vec<&String> = old
                .attributes
                .iter()
                .chain(new.attributes.iter())
                .map(|(name, _)| name)
                .collect();
            names.dedup();
            let mut seen = Vec::new();
            for name in names {
                if seen.contains(&name) {
                    continue;
                }
                seen.push(name);
                let before = old.attributes.iter().find(|(key, _)| key == name);
                let after = new.attributes.iter().find(|(key, _)| key == name);
                if before.map(|(_, value)| value) == after.map(|(_, value)| value) {
                    continue;
                }
                if let Some(filter) = &options.attribute_filter
                    && !filter.contains(name)
                {
                    continue;
                }
                let mut record = RawRecord::new("attributes", id);
                record.attribute_name = Some(name.clone());
                if options.attribute_old_value {
                    record.old_value = before.map(|(_, value)| value.clone());
                }
                records.push(record);
            }
        }
        if options.character_data && old.text.is_some() && old.text != new.text {
            let mut record = RawRecord::new("characterData", id);
            if options.character_data_old_value {
                record.old_value = old.text.clone();
            }
            records.push(record);
        }
    }
    registration.snapshot = snapshot(document, registration.target, options.subtree);
    records
}

/// Wraps raw records as `MutationRecord` objects.
fn record_objects(document: &SharedDocument, records: Vec<RawRecord>) -> JsResult<Vec<Value>> {
    let wrap = |id: Option<NodeID>| -> JsResult<Value> {
        match id {
            Some(id) => crate::node::wrap(document, id),
            None => Ok(Value::Null),
        }
    };
    let prototype = interfaces::shared_prototype("MutationRecord");
    let mut objects = Vec::new();
    for record in records {
        let object = Object::with_prototype(Some(prototype.clone()));
        object.set("type", Value::String(record.kind.into()));
        object.set("target", wrap(Some(record.target))?);
        let added = record
            .added
            .into_iter()
            .map(|id| wrap(Some(id)))
            .collect::<JsResult<Vec<_>>>()?;
        let removed = record
            .removed
            .into_iter()
            .map(|id| wrap(Some(id)))
            .collect::<JsResult<Vec<_>>>()?;
        object.set("addedNodes", interfaces::array(added));
        object.set("removedNodes", interfaces::array(removed));
        object.set("previousSibling", wrap(record.previous_sibling)?);
        object.set("nextSibling", wrap(record.next_sibling)?);
        object.set(
            "attributeName",
            record.attribute_name.map_or(Value::Null, Value::String),
        );
        object.set("attributeNamespace", Value::Null);
        object.set(
            "oldValue",
            record.old_value.map_or(Value::Null, Value::String),
        );
        objects.push(Value::Object(object));
    }
    Ok(objects)
}

impl Registry {
    /// Collects pending records of one observer.
    fn take_records(&self, state: &MutationObserverState) -> Vec<RawRecord> {
        let document = self.document.lock().unwrap();
        let mut registrations = state.registrations.lock().unwrap();
        registrations
            .iter_mut()
            .flat_map(|registration| diff(&document, registration))
            .collect()
    }

    /// Delivers pending records to every observer; returns how many
    /// callbacks ran.
    fn deliver(&self) -> usize {
        let observers = self.observers.lock().unwrap().clone();
        let mut delivered = 0;
        for (object, state) in observers {
            let records = self.take_records(&state);
            if records.is_empty() {
                continue;
            }
            let records = match record_objects(&self.document, records) {
                Ok(records) => records,
                Err(error) => {
                    log::warn!("MutationObserver records could not be built: {error}");
                    continue;
                }
            };
            delivered += 1;
            if let Err(error) = self.evaluator.call_with_this_reentrant(
                &state.callback,
                Value::Object(object.clone()),
                &[interfaces::array(records), Value::Object(object)],
            ) {
                log::warn!("MutationObserver callback threw: {}", error.describe());
            }
        }
        delivered
    }
}

/// Runs the mutation observer checkpoint for `window`: compares snapshots
/// and invokes callbacks. Returns how many callbacks ran.
pub(crate) fn checkpoint(window: &Object) -> usize {
    let registry = {
        let mut registries = registries().lock().unwrap();
        registries.retain(|(weak, _)| weak.upgrade().is_some());
        registries
            .iter()
            .find(|(weak, _)| weak.upgrade().as_ref() == Some(window))
            .map(|(_, registry)| Arc::clone(registry))
    };
    match registry {
        Some(registry) if !registry.observers.lock().unwrap().is_empty() => registry.deliver(),
        _ => 0,
    }
}

fn type_error(message: &str) -> JsError {
    JsError::thrown(interfaces::type_error(message))
}

/// The node a wrapper stands for, from its `__nodeId`.
fn node_id(value: Option<&Value>) -> Option<NodeID> {
    let Some(Value::Object(object)) = value else {
        return None;
    };
    match object.get("__nodeId") {
        Some(Value::Number(id)) if id >= 0.0 => Some(NodeID::new(id as usize)),
        _ => None,
    }
}

fn flag(options: &Object, name: &str) -> Option<bool> {
    options.get(name).map(|value| interfaces::truthy(&value))
}

fn parse_options(value: Option<&Value>) -> JsResult<Options> {
    let Some(Value::Object(init)) = value else {
        return Err(type_error(
            "MutationObserver.observe(): options must include childList, attributes, or characterData",
        ));
    };
    let attribute_filter = match init.get("attributeFilter") {
        Some(Value::Array(list)) => Some(
            (0..list.len())
                .filter_map(|index| list.get(&index.to_string()))
                .map(|value| value.to_string())
                .collect(),
        ),
        _ => None,
    };
    let attribute_old_value = flag(init, "attributeOldValue");
    let character_data_old_value = flag(init, "characterDataOldValue");
    let options = Options {
        child_list: flag(init, "childList").unwrap_or(false),
        attributes: flag(init, "attributes")
            .unwrap_or(attribute_old_value.is_some() || attribute_filter.is_some()),
        character_data: flag(init, "characterData").unwrap_or(character_data_old_value.is_some()),
        subtree: flag(init, "subtree").unwrap_or(false),
        attribute_old_value: attribute_old_value.unwrap_or(false),
        character_data_old_value: character_data_old_value.unwrap_or(false),
        attribute_filter,
    };
    if !options.child_list && !options.attributes && !options.character_data {
        return Err(type_error(
            "MutationObserver.observe(): options must include childList, attributes, or characterData",
        ));
    }
    Ok(options)
}

fn this_mutation_observer() -> JsResult<(Object, Arc<MutationObserverState>)> {
    match js::runtime::host_this() {
        Value::Object(object) => {
            let state = object
                .internal::<MutationObserverState>()
                .ok_or_else(interfaces::illegal_invocation)?;
            Ok((object, state))
        }
        _ => Err(interfaces::illegal_invocation()),
    }
}

fn register_mutation_observer(realm: &mut Realm, registry: Arc<Registry>) -> JsResult<()> {
    let prototype = Object::new();
    let observe_registry = Arc::clone(&registry);
    prototype.set_method(
        "observe",
        Arc::new(move |arguments| {
            let (object, state) = this_mutation_observer()?;
            let target = node_id(arguments.first())
                .ok_or_else(|| type_error("MutationObserver.observe(): target is not a Node"))?;
            let options = parse_options(arguments.get(1))?;
            let snapshot = snapshot(
                &observe_registry.document.lock().unwrap(),
                target,
                options.subtree,
            );
            {
                let mut registrations = state.registrations.lock().unwrap();
                registrations.retain(|registration| registration.target != target);
                registrations.push(Registration {
                    target,
                    options,
                    snapshot,
                });
            }
            let mut observers = observe_registry.observers.lock().unwrap();
            if !observers.iter().any(|(existing, _)| *existing == object) {
                observers.push((object, state));
            }
            Ok(Value::Undefined)
        }),
    );
    let disconnect_registry = Arc::clone(&registry);
    prototype.set_method(
        "disconnect",
        Arc::new(move |_| {
            let (object, state) = this_mutation_observer()?;
            state.registrations.lock().unwrap().clear();
            disconnect_registry
                .observers
                .lock()
                .unwrap()
                .retain(|(existing, _)| *existing != object);
            Ok(Value::Undefined)
        }),
    );
    let take_registry = Arc::clone(&registry);
    prototype.set_method(
        "takeRecords",
        Arc::new(move |_| {
            let (_, state) = this_mutation_observer()?;
            let records = take_registry.take_records(&state);
            Ok(interfaces::array(record_objects(
                &take_registry.document,
                records,
            )?))
        }),
    );
    let constructor_prototype = prototype.clone();
    let constructor = Function::from_host_constructor(
        "MutationObserver",
        Arc::new(|_| {
            Err(type_error(
                "Failed to construct 'MutationObserver': Please use the 'new' operator",
            ))
        }),
        Arc::new(move |arguments| {
            let Some(Value::Function(callback)) = arguments.first() else {
                return Err(type_error("MutationObserver requires a callback"));
            };
            let object = Object::with_prototype(Some(constructor_prototype.clone()));
            object.set_internal(Arc::new(MutationObserverState {
                callback: callback.clone(),
                registrations: Mutex::new(Vec::new()),
            }));
            Ok(Value::Object(object))
        }),
    );
    interfaces::attach(&constructor, &prototype);
    interfaces::expose(
        realm,
        "MutationObserver",
        Value::Function(constructor.clone()),
    )?;
    interfaces::expose(
        realm,
        "WebKitMutationObserver",
        Value::Function(constructor),
    )?;
    let (record_constructor, _) = interfaces::define("MutationRecord", None, None);
    record_constructor.set_read_only_property(
        "prototype",
        Value::Object(interfaces::shared_prototype("MutationRecord")),
    );
    interfaces::expose(realm, "MutationRecord", Value::Function(record_constructor))
}

/// A `DOMRectReadOnly`-like object at the origin with the given size.
fn rect(width: f64, height: f64) -> Value {
    let rect = Object::with_prototype(Some(interfaces::shared_prototype("DOMRectReadOnly")));
    for (name, value) in [
        ("x", 0.0),
        ("y", 0.0),
        ("top", 0.0),
        ("left", 0.0),
        ("width", width),
        ("height", height),
        ("right", width),
        ("bottom", height),
    ] {
        rect.set(name, Value::Number(value));
    }
    Value::Object(rect)
}

/// The state behind an `IntersectionObserver` or `ResizeObserver`.
struct GeometryObserverState {
    callback: Function,
    /// Targets observed and not yet reported, in observation order.
    pending: Mutex<Vec<(NodeID, Value)>>,
    /// Targets currently observed.
    observed: Mutex<Vec<NodeID>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Geometry {
    Intersection,
    Resize,
}

/// Shared context of the geometry observers of one document.
#[derive(Clone)]
struct GeometryContext {
    document: SharedDocument,
    evaluator: ScriptEvaluator,
    set_timeout: Option<Function>,
    now: Option<Function>,
    viewport: (f64, f64),
}

impl GeometryContext {
    fn entry(&self, kind: Geometry, id: NodeID, target: Value) -> Value {
        let size = self.document.lock().unwrap().client_size(id);
        let (width, height) = (size.width, size.height);
        let entry = Object::with_prototype(Some(interfaces::shared_prototype(match kind {
            Geometry::Intersection => "IntersectionObserverEntry",
            Geometry::Resize => "ResizeObserverEntry",
        })));
        entry.set("target", target);
        match kind {
            Geometry::Intersection => {
                let time = self
                    .now
                    .as_ref()
                    .and_then(|now| now.call_with_this(Value::Undefined, &[]).ok())
                    .unwrap_or(Value::Number(0.0));
                entry.set("time", time);
                entry.set("boundingClientRect", rect(width, height));
                entry.set("intersectionRect", rect(width, height));
                entry.set("rootBounds", rect(self.viewport.0, self.viewport.1));
                entry.set("isIntersecting", Value::Boolean(true));
                entry.set("isVisible", Value::Boolean(true));
                entry.set("intersectionRatio", Value::Number(1.0));
            }
            Geometry::Resize => {
                entry.set("contentRect", rect(width, height));
                let size = Object::new();
                size.set("inlineSize", Value::Number(width));
                size.set("blockSize", Value::Number(height));
                let sizes = interfaces::array(vec![Value::Object(size)]);
                for name in [
                    "borderBoxSize",
                    "contentBoxSize",
                    "devicePixelContentBoxSize",
                ] {
                    entry.set(name, sizes.clone());
                }
            }
        }
        Value::Object(entry)
    }

    /// Reports every pending target of `object`'s observer.
    fn deliver(&self, kind: Geometry, object: &Object, state: &GeometryObserverState) {
        let pending = std::mem::take(&mut *state.pending.lock().unwrap());
        if pending.is_empty() {
            return;
        }
        let entries = pending
            .into_iter()
            .map(|(id, target)| self.entry(kind, id, target))
            .collect();
        if let Err(error) = self.evaluator.call_with_this_reentrant(
            &state.callback,
            Value::Object(object.clone()),
            &[interfaces::array(entries), Value::Object(object.clone())],
        ) {
            log::warn!("observer callback threw: {}", error.describe());
        }
    }

    fn queue(&self, kind: Geometry, object: Object, state: Arc<GeometryObserverState>) {
        let context = self.clone();
        let task = Function::from_host(
            "observerDelivery",
            Arc::new(move |_| {
                context.deliver(kind, &object, &state);
                Ok(Value::Undefined)
            }),
        );
        match &self.set_timeout {
            Some(set_timeout) => {
                if let Err(error) = set_timeout.call(&[Value::Function(task), Value::Number(0.0)]) {
                    log::warn!("observer delivery could not be queued: {error}");
                }
            }
            None => log::debug!("observer delivery skipped: no timers"),
        }
    }
}

fn this_geometry_observer() -> JsResult<(Object, Arc<GeometryObserverState>)> {
    match js::runtime::host_this() {
        Value::Object(object) => {
            let state = object
                .internal::<GeometryObserverState>()
                .ok_or_else(interfaces::illegal_invocation)?;
            Ok((object, state))
        }
        _ => Err(interfaces::illegal_invocation()),
    }
}

fn register_geometry_observer(
    realm: &mut Realm,
    kind: Geometry,
    context: GeometryContext,
) -> JsResult<()> {
    let name = match kind {
        Geometry::Intersection => "IntersectionObserver",
        Geometry::Resize => "ResizeObserver",
    };
    let prototype = Object::new();
    let observe_context = context.clone();
    prototype.set_method(
        "observe",
        Arc::new(move |arguments| {
            let (object, state) = this_geometry_observer()?;
            let target = arguments.first().cloned().unwrap_or(Value::Undefined);
            let id = node_id(Some(&target)).ok_or_else(|| {
                type_error(&format!("{name}.observe(): target is not an Element"))
            })?;
            {
                let mut observed = state.observed.lock().unwrap();
                if observed.contains(&id) {
                    return Ok(Value::Undefined);
                }
                observed.push(id);
            }
            let first = {
                let mut pending = state.pending.lock().unwrap();
                pending.push((id, target));
                pending.len() == 1
            };
            if first {
                observe_context.queue(kind, object, state);
            }
            Ok(Value::Undefined)
        }),
    );
    prototype.set_method(
        "unobserve",
        Arc::new(|arguments| {
            let (_, state) = this_geometry_observer()?;
            if let Some(id) = node_id(arguments.first()) {
                state
                    .observed
                    .lock()
                    .unwrap()
                    .retain(|observed| *observed != id);
                state
                    .pending
                    .lock()
                    .unwrap()
                    .retain(|(pending, _)| *pending != id);
            }
            Ok(Value::Undefined)
        }),
    );
    prototype.set_method(
        "disconnect",
        Arc::new(|_| {
            let (_, state) = this_geometry_observer()?;
            state.observed.lock().unwrap().clear();
            state.pending.lock().unwrap().clear();
            Ok(Value::Undefined)
        }),
    );
    let take_context = context.clone();
    prototype.set_method(
        "takeRecords",
        Arc::new(move |_| {
            let (_, state) = this_geometry_observer()?;
            let pending = std::mem::take(&mut *state.pending.lock().unwrap());
            Ok(interfaces::array(
                pending
                    .into_iter()
                    .map(|(id, target)| take_context.entry(kind, id, target))
                    .collect(),
            ))
        }),
    );
    let constructor_prototype = prototype.clone();
    let constructor = Function::from_host_constructor(
        name,
        Arc::new(move |_| {
            Err(type_error(&format!(
                "Failed to construct '{name}': Please use the 'new' operator"
            )))
        }),
        Arc::new(move |arguments| {
            let Some(Value::Function(callback)) = arguments.first() else {
                return Err(type_error(&format!("{name} requires a callback")));
            };
            let object = Object::with_prototype(Some(constructor_prototype.clone()));
            if kind == Geometry::Intersection {
                let options = match arguments.get(1) {
                    Some(Value::Object(options)) => Some(options.clone()),
                    _ => None,
                };
                let option = |key: &str| options.as_ref().and_then(|options| options.get(key));
                object.set("root", option("root").unwrap_or(Value::Null));
                object.set(
                    "rootMargin",
                    Value::String(
                        option("rootMargin")
                            .map_or_else(|| "0px 0px 0px 0px".into(), |value| value.to_string()),
                    ),
                );
                let thresholds = match option("threshold") {
                    Some(Value::Array(list)) => Value::Array(list),
                    Some(Value::Number(threshold)) => {
                        interfaces::array(vec![Value::Number(threshold)])
                    }
                    _ => interfaces::array(vec![Value::Number(0.0)]),
                };
                object.set("thresholds", thresholds);
            }
            object.set_internal(Arc::new(GeometryObserverState {
                callback: callback.clone(),
                pending: Mutex::new(Vec::new()),
                observed: Mutex::new(Vec::new()),
            }));
            Ok(Value::Object(object))
        }),
    );
    interfaces::attach(&constructor, &prototype);
    interfaces::expose(realm, name, Value::Function(constructor))?;
    let entry_name = match kind {
        Geometry::Intersection => "IntersectionObserverEntry",
        Geometry::Resize => "ResizeObserverEntry",
    };
    let (entry_constructor, _) = interfaces::define(entry_name, None, None);
    entry_constructor.set_read_only_property(
        "prototype",
        Value::Object(interfaces::shared_prototype(entry_name)),
    );
    interfaces::expose(realm, entry_name, Value::Function(entry_constructor))
}

/// Registers the three observer interfaces for `document` in `realm`.
pub(crate) fn register(realm: &mut Realm, document: &SharedDocument) -> JsResult<()> {
    let window = match realm.registered_global_value("window") {
        Some(Value::Object(window)) => Some(window),
        _ => None,
    };
    let registry = Arc::new(Registry {
        document: Arc::clone(document),
        evaluator: realm.script_evaluator(),
        observers: Mutex::new(Vec::new()),
    });
    if let Some(window) = &window {
        let mut registries = registries().lock().unwrap();
        registries.retain(|(weak, _)| weak.upgrade().is_some_and(|existing| existing != *window));
        registries.push((window.downgrade(), Arc::clone(&registry)));
    }
    register_mutation_observer(realm, registry)?;
    let number = |name: &str| match window.as_ref().and_then(|window| window.get(name)) {
        Some(Value::Number(value)) => value,
        _ => 0.0,
    };
    let context = GeometryContext {
        document: Arc::clone(document),
        evaluator: realm.script_evaluator(),
        set_timeout: match realm.registered_global_value("setTimeout") {
            Some(Value::Function(function)) => Some(function),
            _ => None,
        },
        now: window
            .as_ref()
            .and_then(|window| window.get("performance"))
            .and_then(|performance| match performance {
                Value::Object(performance) => performance.get("now"),
                _ => None,
            })
            .and_then(|now| match now {
                Value::Function(now) => Some(now),
                _ => None,
            }),
        viewport: (number("innerWidth"), number("innerHeight")),
    };
    register_geometry_observer(realm, Geometry::Intersection, context.clone())?;
    register_geometry_observer(realm, Geometry::Resize, context)?;
    let (rect_constructor, _) = interfaces::define("DOMRectReadOnly", None, None);
    rect_constructor.set_read_only_property(
        "prototype",
        Value::Object(interfaces::shared_prototype("DOMRectReadOnly")),
    );
    interfaces::expose(realm, "DOMRectReadOnly", Value::Function(rect_constructor))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use js::{Realm, Value};

    use crate::Document;

    fn realm(html: &str) -> (Realm, js::Object) {
        let mut realm = Realm::new();
        let window = crate::register_window_with_url(&mut realm, "https://example.test/").unwrap();
        let document = Document::from_html_document(&html::parse_raw_html(html));
        crate::register_shared_document_with_location(
            &mut realm,
            Arc::new(Mutex::new(document)),
            js::Object::new(),
        )
        .unwrap();
        (realm, window)
    }

    #[test]
    fn mutation_records_arrive_at_the_next_microtask_checkpoint() {
        let (realm, window) = realm("<div id='root'><p id='a' class='x'>t</p></div>");
        realm
            .evaluate_script(
                "var log = [];\
                 var root = document.getElementById('root');\
                 new MutationObserver(function (records, observer) {\
                   records.forEach(function (r) {\
                     log.push(r.type + ':' + (r.attributeName || '') + ':' + r.addedNodes.length +\
                              ':' + r.removedNodes.length + ':' + (r.oldValue || ''));\
                   });\
                 }).observe(root, {childList: true, subtree: true, attributes: true,\
                                   attributeOldValue: true});\
                 var span = document.createElement('span'); root.appendChild(span);\
                 document.getElementById('a').setAttribute('class', 'y');\
                 log.length",
            )
            .unwrap();
        assert_eq!(
            realm.evaluate_script("log.join()"),
            Ok(Value::String(String::new()))
        );
        crate::run_window_microtasks(&window).unwrap();
        assert_eq!(
            realm.evaluate_script("log.join()"),
            Ok(Value::String(
                "childList::1:0:,attributes:class:0:0:x".into()
            ))
        );
        realm.evaluate_script("root.removeChild(span);").unwrap();
        crate::run_window_microtasks(&window).unwrap();
        assert_eq!(
            realm.evaluate_script("log[log.length - 1]"),
            Ok(Value::String("childList::0:1:".into()))
        );
    }

    #[test]
    fn take_records_and_disconnect() {
        let (realm, window) = realm("<div id='root'></div>");
        assert_eq!(
            realm.evaluate_script(
                "var calls = 0; var root = document.getElementById('root');\
                 var o = new MutationObserver(function () { calls++; });\
                 o.observe(root, {attributes: true, attributeFilter: ['data-a']});\
                 root.setAttribute('data-b', '1'); root.setAttribute('data-a', '1');\
                 var taken = o.takeRecords(); o.disconnect(); root.setAttribute('data-a', '2');\
                 taken.length + ':' + taken[0].attributeName"
            ),
            Ok(Value::String("1:data-a".into()))
        );
        crate::run_window_microtasks(&window).unwrap();
        assert_eq!(realm.evaluate_script("calls"), Ok(Value::Number(0.0)));
    }

    #[test]
    fn geometry_observers_report_each_target_once() {
        let (realm, window) = realm("<div id='a'></div><div id='b'></div>");
        realm
            .evaluate_script(
                "var seen = []; var io = new IntersectionObserver(function (entries) {\
                   entries.forEach(function (e) { seen.push('io:' + e.target.id + ':' + e.isIntersecting); });\
                 }, {threshold: 0.5});\
                 io.observe(document.getElementById('a')); io.observe(document.getElementById('b'));\
                 new ResizeObserver(function (entries) { seen.push('ro:' + entries.length); })\
                   .observe(document.getElementById('a'));",
            )
            .unwrap();
        crate::run_window_timers(&window).unwrap();
        assert_eq!(
            realm.evaluate_script("seen.join() + '|' + io.thresholds[0]"),
            Ok(Value::String("io:a:true,io:b:true,ro:1|0.5".into()))
        );
    }
}
