//! Script-visible documents and the JavaScript `document` binding.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use css::ComputedStyles;
use html::{ClassList, HTMLDocument, Namespace, NodeID, NodeKind};
use js::{JsError, JsResult, Object, Realm, ScriptEvaluator, Value};

use crate::custom_elements::CustomElementRegistry;
use crate::dom_exception::DomException;
use crate::element::{
    Element, element_object, invoke_attribute_changed_callback, invoke_lifecycle_callback,
    wrap_element,
};
use crate::event::{EventTarget, EventTargetRef, dispatch_event_at};
use crate::selection::{document_get_selection, new_selection};
use crate::selector::SelectorError;

mod control_state;

pub(crate) use control_state::{TextControlKind, set_script_textarea_value};

fn is_value_mode_input(input_type: &str) -> bool {
    !matches!(
        input_type,
        "checkbox" | "radio" | "button" | "submit" | "reset" | "image"
    )
}

/// Implements JavaScript `document.getElementById(id)`.
pub fn get_element_by_id(document: &Document, arguments: &[Value]) -> JsResult<Value> {
    let [Value::String(id)] = arguments else {
        log::debug!("document.getElementById() called with invalid arguments");
        return Err(JsError::new(
            "document.getElementById() expects one id string",
        ));
    };

    log::debug!("document.getElementById({id:?})");
    Ok(match document.get_element_by_id(id) {
        Some(element) => Value::Object(element_object(
            element.clone(),
            Arc::new(Mutex::new(document.clone())),
        )),
        None => Value::Null,
    })
}

/// Installs document-wide tag lookup, including the document element.
///
/// Results preserve tree order, namespace matching, and wrapper identity.
/// Limitation: this shares Element's snapshot HTMLCollection implementation;
/// later DOM mutations are visible on a new query, not on an existing result.
fn install_get_elements_by_tag_name(object: &Object, document: &Arc<Mutex<Document>>) {
    use crate::element::get_elements_by_tag_name::{collection, matching_descendants};
    let document = Arc::clone(document);
    object.set_method(
        "getElementsByTagName",
        Arc::new(move |arguments| {
            let argument = arguments.first().ok_or_else(|| {
                crate::element::thrown_exception(
                    "TypeError",
                    "Document.getElementsByTagName() requires 1 argument, but 0 were present",
                )
            })?;
            let name = argument.to_string();
            let matches = {
                let locked = document.lock().unwrap();
                locked
                    .html_document()
                    .map(|source| matching_descendants(source, *source.get_root(), &name))
                    .unwrap_or_default()
            };
            let mut entries = Vec::with_capacity(matches.len());
            for (id, names) in matches {
                entries.push((crate::element::wrap_element(&document, id)?, names));
            }
            Ok(Value::Array(collection(entries)))
        }),
    );
}

/// Installs `document.getElementsByName(name)`.
///
/// Returns the HTML-namespace elements whose `name` attribute equals the
/// argument exactly (case-sensitive), in tree order, as shared wrappers. The
/// argument is converted with `ToString`; calling it without one throws a
/// `TypeError`.
///
/// Limitation: the DOM returns a live `NodeList`; this returns a snapshot
/// array-like (with `item()`) taken when the method is called.
fn install_get_elements_by_name(object: &Object, document: &Arc<Mutex<Document>>) {
    use crate::element::get_elements_by_tag_name::{collection, matching_descendants};
    let document = Arc::clone(document);
    object.set_method(
        "getElementsByName",
        Arc::new(move |arguments| {
            let argument = arguments.first().ok_or_else(|| {
                crate::element::thrown_exception(
                    "TypeError",
                    "Document.getElementsByName() requires 1 argument, but 0 were present",
                )
            })?;
            let name = argument.to_string();
            let matches = {
                let locked = document.lock().unwrap();
                locked
                    .html_document()
                    .map(|source| matching_descendants(source, *source.get_root(), "*"))
                    .unwrap_or_default()
            };
            let mut entries = Vec::new();
            for (id, names) in matches {
                // `matching_descendants` reports `name` only for HTML elements.
                if names.1.as_deref() == Some(name.as_str()) {
                    entries.push((crate::element::wrap_element(&document, id)?, names));
                }
            }
            Ok(Value::Array(collection(entries)))
        }),
    );
}

/// Registers the DOM methods, the shared Node interface, and the Event constructor supported by this crate
/// on the global JavaScript environment.
///
/// Document, Element, Text, Comment, and DocumentType wrappers share Node
/// methods and stable identities. Node traversal, live childNodes, text editing,
/// normalization, cloning, comparison, namespace lookup, and tree mutation use
/// the existing HTML arena. Cross-document adoption throws NotSupportedError.
/// Shadow/attribute/processing-instruction nodes, MutationObserver
/// notifications, and live Range adjustments are not yet implemented. Node
/// getters are own host accessors until the engine supports receiver-aware
/// prototype accessors. CharacterData wrappers currently expose data and Node
/// members; their other specialized interface methods are not implemented.
/// Namespace lookup uses the arena's namespace enum and raw xmlns attributes;
/// namespace prefixes on element names and namespaced Attr objects are not modeled.
/// childNodes supplies live indexed access, item(), forEach(), and the
/// NodeList iterator methods (`keys()`, `values()`, `entries()`, and
/// `Symbol.iterator`).
///
/// `document.getElementsByTagName(name)` matches descendants in tree order,
/// including the document element, and returns shared element wrappers.
/// Its HTMLCollection is currently a snapshot: query again after DOM changes.
///
/// The same `Document` object is exposed as both the global `document` and
/// `window.document`, matching the HTML Standard's readonly
/// `Window.document` attribute. Assignment to `window.document` cannot replace
/// the reference; strict-mode assignment errors are not modeled by the
/// JavaScript engine.
pub fn register_document(realm: &mut Realm, document: Document) -> JsResult<()> {
    register_document_inner(realm, document, None)
}

/// Registers a document whose `location` property shares the active
/// `window.location` object.
pub fn register_document_with_location(
    realm: &mut Realm,
    document: Document,
    location: Object,
) -> JsResult<()> {
    register_shared_document_with_location(realm, Arc::new(Mutex::new(document)), location)
}

/// Registers `document` like [`register_document_with_location`], keeping the
/// caller's handle to the document that scripts mutate.
///
/// Script DOM changes made through `document` and the element objects it
/// returns, such as `setAttribute()` or `appendChild()`, are applied to the
/// shared document, so a browser shell can read the live tree back with
/// [`Document::html_document`] and lay it out again. Element objects created
/// for event targets by [`dispatch_click_at_live`](crate::dispatch_click_at_live)
/// share it too.
pub fn register_shared_document_with_location(
    realm: &mut Realm,
    document: Arc<Mutex<Document>>,
    location: Object,
) -> JsResult<()> {
    register_shared_document(realm, document, Some(location))
}

fn register_document_inner(
    realm: &mut Realm,
    document: Document,
    location: Option<Object>,
) -> JsResult<()> {
    register_shared_document(realm, Arc::new(Mutex::new(document)), location)
}

pub(crate) fn register_shared_document(
    realm: &mut Realm,
    shared_document: Arc<Mutex<Document>>,
    location: Option<Object>,
) -> JsResult<()> {
    let evaluator = realm.script_evaluator();
    {
        let document = shared_document.lock().unwrap();
        document.event_target.lock().unwrap().evaluator = Some(evaluator.clone());
    }
    shared_document.lock().unwrap().event_evaluator = Some(evaluator);
    log::debug!(
        "registering document bindings ({} elements)",
        shared_document.lock().unwrap().elements.len()
    );
    let document_object = Object::new();
    let selection = new_selection();
    let document_selection = selection.clone();
    document_object.set_method(
        "getSelection",
        Arc::new(move |arguments| document_get_selection(&document_selection, arguments)),
    );
    if let Some(location) = location {
        let location_getter = location.clone();
        let location_setter = location;
        document_object.define_accessor(
            "location",
            Arc::new(move || Ok(Value::Object(location_getter.clone()))),
            Some(Arc::new(move |value| {
                location_setter.set_property("href", value)
            })),
        );
    }
    let custom_elements_registry =
        realm
            .registered_global_value("customElements")
            .and_then(|value| match value {
                Value::Object(registry) => Some(registry),
                _ => None,
            });
    let custom_elements_registry = match custom_elements_registry {
        Some(registry) => registry,
        None => {
            let registry =
                CustomElementRegistry::new_with_evaluator(Some(realm.script_evaluator())).object();
            realm.register_global_value("customElements", Value::Object(registry.clone()))?;
            registry
        }
    };
    if let Some(Value::Function(define)) = custom_elements_registry.get("define") {
        let define_document = shared_document.clone();
        let define_registry = custom_elements_registry.clone();
        custom_elements_registry.set_method(
            "define",
            Arc::new(move |arguments| {
                let result = define.call(arguments)?;
                if let Some(Value::String(name)) = arguments.first() {
                    let candidates = define_document
                        .lock()
                        .unwrap()
                        .elements
                        .iter()
                        .filter(|element| element.local_name == *name)
                        .cloned()
                        .collect::<Vec<_>>();
                    for element in candidates {
                        let _ = script_element_object(&define_document, &define_registry, element);
                    }
                }
                Ok(result)
            }),
        );
    }
    let upgrade_document = shared_document.clone();
    let upgrade_registry = custom_elements_registry.clone();
    custom_elements_registry.set_method(
        "upgrade",
        Arc::new(move |arguments| {
            let [Value::Object(root)] = arguments else {
                return Err(JsError::new(
                    "TypeError: CustomElementRegistry.upgrade() expects a Node",
                ));
            };
            let Some(Value::Number(root_id)) = root.get("__nodeId") else {
                return Err(JsError::new(
                    "TypeError: CustomElementRegistry.upgrade() expects a Node",
                ));
            };
            let elements = upgrade_document
                .lock()
                .unwrap()
                .inclusive_descendant_elements(NodeID::new(root_id as usize));
            if elements.is_empty() {
                return Err(JsError::new(
                    "TypeError: CustomElementRegistry.upgrade() expects a Node",
                ));
            }
            for element in elements {
                let _ = script_element_object(&upgrade_document, &upgrade_registry, element);
            }
            Ok(Value::Undefined)
        }),
    );
    if let Some(root) = shared_document
        .lock()
        .unwrap()
        .html_document()
        .map(|document| *document.get_root())
    {
        // The document node is the parent of the root element. Tagging the
        // script object lets tree APIs such as `parentNode` and
        // `compareDocumentPosition` treat it as that node.
        document_object.set("__nodeId", Value::Number(root.get() as f64));
    }
    let body_document = shared_document.clone();
    document_object.define_accessor(
        "body",
        Arc::new(move || {
            let body = {
                let document = body_document.lock().unwrap();
                document.html_document().and_then(|html| {
                    html.get_nodes()
                        .iter()
                        .enumerate()
                        .find_map(|(index, node)| match node.get_kind() {
                            NodeKind::Element(element) if element.get_name() == "body" => {
                                Some(NodeID::new(index))
                            }
                            _ => None,
                        })
                })
            };
            match body {
                Some(node) => wrap_element(&body_document, node),
                None => Ok(Value::Null),
            }
        }),
        None,
    );
    let active_element_document = shared_document.clone();
    document_object.define_accessor(
        "activeElement",
        Arc::new(move || {
            let active = {
                let document = active_element_document.lock().unwrap();
                document
                    .focused_element()
                    .filter(|node| document.is_connected(*node))
            };
            match active {
                Some(node) => wrap_element(&active_element_document, node),
                None => Ok(Value::Null),
            }
        }),
        None,
    );
    shared_document.lock().unwrap().script_bindings = Some(ScriptBindings {
        document: document_object.clone(),
        registry: custom_elements_registry.clone(),
        node_prototype: Object::new(),
        node_list_prototype: Object::new(),
        element_prototype: Object::new(),
        document_prototype: Object::new(),
        interfaces: Default::default(),
    });
    let get_element_document = shared_document.clone();
    let get_element_registry = custom_elements_registry.clone();
    document_object.set_method(
        "getElementById",
        Arc::new(move |arguments| {
            let [Value::String(id)] = arguments else {
                log::debug!("document.getElementById() called with invalid arguments");
                return Err(JsError::new(
                    "document.getElementById() expects one id string",
                ));
            };
            let element = {
                get_element_document
                    .lock()
                    .unwrap()
                    .get_element_by_id(id)
                    .cloned()
            };
            log::debug!("document.getElementById({id:?}) bridged to the DOM");
            Ok(match element {
                Some(element) => Value::Object(script_element_object(
                    &get_element_document,
                    &get_element_registry,
                    element,
                )?),
                None => Value::Null,
            })
        }),
    );
    install_get_elements_by_tag_name(&document_object, &shared_document);
    install_get_elements_by_name(&document_object, &shared_document);
    // `document.createEvent(interface)`; see `event_interfaces::create_event`.
    document_object.set_method(
        "createEvent",
        Arc::new(|arguments| {
            let Some(interface) = arguments.first() else {
                return Err(crate::element::thrown_exception(
                    "TypeError",
                    "Document.createEvent() requires 1 argument, but 0 were present",
                ));
            };
            crate::event_interfaces::create_event(&interface.to_string())
        }),
    );
    crate::range::install(realm, &document_object, &shared_document)?;
    crate::tree_walker::install_document(&document_object);
    crate::tree_walker::register(realm)?;
    crate::style_sheets::install_document(realm, &document_object, &shared_document)?;
    let by_class_document = shared_document.clone();
    let by_class_registry = custom_elements_registry.clone();
    document_object.set_method(
        "getElementsByClassName",
        Arc::new(move |arguments| {
            let class_names = match arguments.first() {
                Some(value) => value.to_string(),
                None => {
                    return Err(JsError::new(
                        "document.getElementsByClassName() expects a class names string",
                    ));
                }
            };
            let elements = by_class_document
                .lock()
                .unwrap()
                .get_elements_by_class_name(&class_names);
            log::debug!(
                "document.getElementsByClassName({class_names:?}) matched {} elements",
                elements.len()
            );
            // A static array stands in for the live HTMLCollection.
            let collection = Object::new();
            for (index, element) in elements.into_iter().enumerate() {
                let object =
                    script_element_object(&by_class_document, &by_class_registry, element)?;
                collection.set(index.to_string(), Value::Object(object));
            }
            collection.set("length", Value::Number(collection.len() as f64));
            Ok(Value::Array(collection))
        }),
    );
    let create_ns_document = shared_document.clone();
    let create_ns_registry = custom_elements_registry.clone();
    document_object.set_method(
        "createElementNS",
        Arc::new(move |arguments| {
            let namespace = match arguments.first() {
                None | Some(Value::Null | Value::Undefined) => None,
                Some(value) => Some(value.to_string()),
            };
            let qualified_name = arguments.get(1).map(Value::to_string).unwrap_or_default();
            let element = create_ns_document
                .lock()
                .unwrap()
                .create_element_ns(namespace.as_deref(), &qualified_name)?;
            let object = script_element_object(&create_ns_document, &create_ns_registry, element)?;
            Ok(Value::Object(object))
        }),
    );
    let create_element_document = shared_document.clone();
    let create_element_registry = custom_elements_registry.clone();
    document_object.set_method(
        "createElement",
        Arc::new(move |arguments| {
            let [Value::String(local_name)] = arguments else {
                return Err(JsError::new(
                    "document.createElement() expects a local name",
                ));
            };
            let element = create_element_document
                .lock()
                .unwrap()
                .create_element(local_name)?;
            let object =
                script_element_object(&create_element_document, &create_element_registry, element)?;
            Ok(Value::Object(object))
        }),
    );
    crate::node::register(realm, &shared_document)?;
    crate::document_properties::install(&document_object, &shared_document);
    crate::document_properties::register_image_constructor(realm, &shared_document)?;
    crate::event_constructors::register(realm)?;
    crate::abort::register(realm)?;
    crate::message_channel::register(realm)?;
    crate::observers::register(realm, &shared_document)?;
    crate::web_animations::register(realm, &document_object)?;
    crate::dom_parser::register(realm, &shared_document)?;
    let document_value = Value::Object(document_object.clone());
    let window_object = match realm.registered_global_value("window") {
        Some(Value::Object(window)) => window,
        _ => Object::new(),
    };
    for name in [
        "Node",
        "Document",
        "Element",
        "EventTarget",
        "CustomEvent",
        "InputEvent",
    ] {
        if let Some(constructor) = realm.registered_global_value(name) {
            window_object.set(name, constructor);
        }
    }
    document_object.set("defaultView", Value::Object(window_object.clone()));
    crate::event_handler::install_content_attribute_handlers(&shared_document, &window_object);
    // A trusted keydown targets the focused element first, then bubbles to
    // the document and Window. Window registration happens before Document
    // registration, so install the document-aware dispatcher here.
    let keydown_document = Arc::clone(&shared_document);
    let keydown_window = window_object.clone();
    window_object.set_method(
        "__dispatchKeydown",
        Arc::new(move |arguments| {
            let Some(Value::Function(create)) = keydown_window.get("__createKeydownEvent") else {
                return Err(JsError::runtime(
                    "window keydown event constructor is not installed",
                ));
            };
            let event = create.call(arguments)?;
            let focused = {
                let document = keydown_document.lock().unwrap();
                document
                    .focused_element()
                    .filter(|node| document.is_connected(*node))
            };
            let Some(node) = focused else {
                let Some(Value::Function(dispatch)) =
                    keydown_window.get("__dispatchKeydownAtWindow")
                else {
                    return Err(JsError::runtime(
                        "window keydown dispatcher is not installed",
                    ));
                };
                return dispatch.call(&[event]);
            };
            let Value::Object(target) = wrap_element(&keydown_document, node)? else {
                return Err(JsError::runtime("focused keydown target is not an element"));
            };
            let snapshot = keydown_document.lock().unwrap().clone();
            let result =
                dispatch_event_at(&snapshot, Some(node), &target, std::slice::from_ref(&event))?;
            let Value::Object(event_object) = &event else {
                return Err(JsError::runtime("keydown event is not an object"));
            };
            if matches!(
                event_object.get("__stopPropagation"),
                Some(Value::Boolean(true))
            ) {
                return Ok(result);
            }
            let Some(Value::Function(dispatch)) = keydown_window.get("__dispatchKeydownAtWindow")
            else {
                return Err(JsError::runtime(
                    "window keydown dispatcher is not installed",
                ));
            };
            let window_result = dispatch.call(&[event])?;
            match (result, window_result) {
                (Value::Boolean(false), _) | (_, Value::Boolean(false)) => {
                    Ok(Value::Boolean(false))
                }
                _ => Ok(Value::Boolean(true)),
            }
        }),
    );
    // A trusted keyup follows the same focused-element -> document -> Window
    // path as keydown. The event dispatch is routed through the Node/Event
    // implementation so node listeners observe the event before window.
    let keyup_document = Arc::clone(&shared_document);
    let keyup_window = window_object.clone();
    window_object.set_method(
        "__dispatchKeyup",
        Arc::new(move |arguments| {
            let Some(Value::Function(create)) = keyup_window.get("__createKeyupEvent") else {
                return Err(JsError::runtime(
                    "window keyup event constructor is not installed",
                ));
            };
            let event = create.call(arguments)?;
            let focused = {
                let document = keyup_document.lock().unwrap();
                document
                    .focused_element()
                    .filter(|node| document.is_connected(*node))
            };
            let Some(node) = focused else {
                let Some(Value::Function(dispatch)) = keyup_window.get("__dispatchKeyupAtWindow")
                else {
                    return Err(JsError::runtime("window keyup dispatcher is not installed"));
                };
                return dispatch.call(&[event]);
            };
            let Value::Object(target) = wrap_element(&keyup_document, node)? else {
                return Err(JsError::runtime("focused keyup target is not an element"));
            };
            let snapshot = keyup_document.lock().unwrap().clone();
            let result =
                dispatch_event_at(&snapshot, Some(node), &target, std::slice::from_ref(&event))?;
            let Value::Object(event_object) = &event else {
                return Err(JsError::runtime("keyup event is not an object"));
            };
            if matches!(
                event_object.get("__stopPropagation"),
                Some(Value::Boolean(true))
            ) {
                return Ok(result);
            }
            let Some(Value::Function(dispatch)) = keyup_window.get("__dispatchKeyupAtWindow")
            else {
                return Err(JsError::runtime("window keyup dispatcher is not installed"));
            };
            let window_result = dispatch.call(&[event])?;
            match (result, window_result) {
                (Value::Boolean(false), _) | (_, Value::Boolean(false)) => {
                    Ok(Value::Boolean(false))
                }
                _ => Ok(Value::Boolean(true)),
            }
        }),
    );
    let computed_style_document = shared_document.clone();
    window_object.set_method(
        "getComputedStyle",
        Arc::new(move |arguments| get_computed_style(&computed_style_document, arguments)),
    );
    let window_selection = selection.clone();
    window_object.set_method(
        "getSelection",
        Arc::new(move |arguments| document_get_selection(&window_selection, arguments)),
    );
    if let Some(get_selection) = window_object.get("getSelection") {
        realm.register_global_value("getSelection", get_selection)?;
    }
    if let Some(fonts) = crate::window_misc::new_font_face_set(realm) {
        document_object.set_read_only("fonts", fonts);
    }
    window_object.set_read_only("document", document_value.clone());
    realm.register_global_value("document", document_value)?;
    if realm.registered_global_value("window").is_none() {
        realm.register_global_value("window", Value::Object(window_object))?;
    }
    Ok(())
}

/// Implements the CSSOM `Window.getComputedStyle()` method.
///
/// The returned object exposes the cascaded declarations currently computed
/// for the target element. Unsupported pseudo-elements are rejected as
/// required by CSSOM; pseudo-element layout and generated content are not yet
/// represented by this renderer.
fn get_computed_style(document: &Arc<Mutex<Document>>, arguments: &[Value]) -> JsResult<Value> {
    let Some(Value::Object(element)) = arguments.first() else {
        return Err(JsError::new(
            "TypeError: getComputedStyle() expects an Element",
        ));
    };
    if let Some(value) = arguments.get(1) {
        let pseudo = match value {
            Value::String(pseudo) => pseudo.as_str(),
            Value::Null => "",
            _ => return Err(JsError::new("TypeError: pseudo-element must be a string")),
        };
        if !pseudo.is_empty() {
            return Err(JsError::new(
                "TypeError: pseudo-elements are not supported by this renderer",
            ));
        }
    }
    let Some(Value::Number(node)) = element.get("__nodeId") else {
        return Err(JsError::new(
            "TypeError: getComputedStyle() expects an Element",
        ));
    };
    let node = NodeID::new(node as usize);
    if document.lock().unwrap().element_snapshot(node).is_none() {
        return Err(JsError::new("TypeError: element is not from this document"));
    }
    Ok(Value::Object(computed_style_object(document, node)))
}

fn computed_style_object(document: &Arc<Mutex<Document>>, node: NodeID) -> Object {
    let styles = document.lock().unwrap().computed_styles();
    // Internal properties the engine keeps for itself are not exposed.
    let declarations: Vec<_> = styles
        .declarations_for(node)
        .unwrap_or_default()
        .iter()
        .filter(|declaration| !declaration.property.starts_with("-internal-"))
        .collect();
    let object = Object::new();
    let node_id = node.get() as f64;
    object.set_read_only("cssText", Value::String(String::new()));
    object.set_read_only("length", Value::Number(declarations.len() as f64));
    object.set_method(
        "getPropertyValue",
        Arc::new({
            let document = document.clone();
            move |arguments| {
                let Some(Value::String(property)) = arguments.first() else {
                    return Err(JsError::new("getPropertyValue() expects a property name"));
                };
                let styles = document.lock().unwrap().computed_styles();
                let property = normalize_css_property(property);
                let value = if property.starts_with("-internal-") {
                    ""
                } else {
                    styles
                        .value_for(node, &property)
                        .or_else(|| initial_computed_value(&property))
                        .unwrap_or("")
                };
                Ok(Value::String(value.to_owned()))
            }
        }),
    );
    object.set_method(
        "setProperty",
        Arc::new(|_| Err(JsError::new("NoModificationAllowedError"))),
    );
    for declaration in declarations {
        let property = declaration.property.clone();
        let javascript_name = css_property_to_js(&property);
        let document_for_property = document.clone();
        let property_for_getter = property.clone();
        object.define_accessor(
            &javascript_name,
            Arc::new(move || {
                let styles = document_for_property.lock().unwrap().computed_styles();
                Ok(Value::String(
                    styles
                        .value_for(node, &property_for_getter)
                        .unwrap_or("")
                        .to_owned(),
                ))
            }),
            None,
        );
        if property != javascript_name {
            let document_for_property = document.clone();
            let property_for_getter = property.clone();
            object.define_accessor(
                &property,
                Arc::new(move || {
                    let styles = document_for_property.lock().unwrap().computed_styles();
                    Ok(Value::String(
                        styles
                            .value_for(node, &property_for_getter)
                            .unwrap_or("")
                            .to_owned(),
                    ))
                }),
                None,
            );
        }
    }
    object.set_read_only("__nodeId", Value::Number(node_id));
    // Properties without a cascaded value still read as their initial value
    // when the engine knows it, so `getComputedStyle(el).visibility` is
    // "visible" rather than `undefined`.
    let hook_document = document.clone();
    object.set_property_hooks(
        Arc::new(move |name| {
            let is_property_name = name.chars().next().is_some_and(|c| c.is_ascii_lowercase())
                && name.chars().all(|c| c.is_ascii_alphanumeric());
            if !is_property_name {
                return Ok(None);
            }
            let property = js_property_to_css(name);
            let styles = hook_document.lock().unwrap().computed_styles();
            Ok(styles
                .value_for(node, &property)
                .or_else(|| initial_computed_value(&property))
                .map(|value| Value::String(value.to_owned())))
        }),
        Arc::new(|_, _| Ok(false)),
        Arc::new(|| Ok(Vec::new())),
    );
    object
}

/// The computed value of `property` (CSS name) on an element the cascade
/// gave no value, for commonly read properties whose initial value is a
/// keyword.
fn initial_computed_value(property: &str) -> Option<&'static str> {
    Some(match property {
        "visibility" => "visible",
        "position" => "static",
        "float"
        | "clear"
        | "transform"
        | "box-shadow"
        | "text-transform"
        | "max-width"
        | "max-height"
        | "background-image"
        | "text-decoration-line"
        | "animation-name" => "none",
        "opacity" => "1",
        "z-index" | "width" | "height" | "top" | "right" | "bottom" | "left" | "pointer-events"
        | "cursor" | "overflow-anchor" => "auto",
        "overflow" | "overflow-x" | "overflow-y" => "visible",
        "box-sizing" => "content-box",
        "direction" => "ltr",
        "white-space" | "font-style" | "letter-spacing" | "word-spacing" => "normal",
        "font-weight" => "400",
        "background-color" => "rgba(0, 0, 0, 0)",
        "text-align" => "start",
        "vertical-align" => "baseline",
        "content" => "normal",
        "transition-duration" | "animation-duration" => "0s",
        _ if property.starts_with("margin-")
            || property.starts_with("padding-")
            || (property.starts_with("border-") && property.ends_with("-width")) =>
        {
            "0px"
        }
        _ => return None,
    })
}

/// Converts a camelCase IDL attribute name (`backgroundColor`,
/// `webkitTransform`) to its CSS property name.
fn js_property_to_css(name: &str) -> String {
    let mut property = String::with_capacity(name.len() + 4);
    for character in name.chars() {
        if character.is_ascii_uppercase() {
            property.push('-');
            property.push(character.to_ascii_lowercase());
        } else {
            property.push(character);
        }
    }
    for prefix in ["webkit-", "moz-", "ms-"] {
        if property.starts_with(prefix) {
            property.insert(0, '-');
            break;
        }
    }
    if property == "css-float" {
        property = "float".into();
    }
    property
}

fn normalize_css_property(property: &str) -> String {
    if property.starts_with("--") {
        property.to_owned()
    } else {
        property.to_ascii_lowercase()
    }
}

fn css_property_to_js(property: &str) -> String {
    let mut result = String::with_capacity(property.len());
    let mut uppercase_next = false;
    for character in property.chars() {
        if character == '-' {
            uppercase_next = true;
        } else if uppercase_next {
            result.extend(character.to_uppercase());
            uppercase_next = false;
        } else {
            result.push(character);
        }
    }
    result
}

/// Registers a document on an already-created window.
///
/// This compatibility entry point preserves the browser crate's older
/// registration boundary. `window` must be the same object registered in
/// `realm`; the current document registration resolves that object from the
/// realm so the document cannot be attached to a different global.
pub fn register_document_on_window(
    realm: &mut Realm,
    document: Document,
    window: Object,
) -> JsResult<()> {
    let _ = window;
    register_document(realm, document)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InputValueState {
    value: String,
    dirty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InputSelectionState {
    start: usize,
    end: usize,
}

/// The live selectedness and dirtiness state of an option element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OptionSelectionState {
    pub(crate) selected: bool,
    pub(crate) dirty: bool,
}

/// Script-visible `document` object.
#[derive(Debug, Clone)]
pub struct Document {
    pub(crate) elements: Vec<Element>,
    pub(crate) source_document: Option<HTMLDocument>,
    pub(crate) event_target: Arc<Mutex<EventTarget>>,
    pub(crate) event_targets: Arc<Mutex<HashMap<usize, EventTargetRef>>>,
    /// Forms currently validating or dispatching a submit event.
    pub(crate) firing_submit_events: HashSet<NodeID>,
    custom_element_nodes: HashSet<NodeID>,
    script_elements: HashMap<NodeID, Object>,
    /// Current values and dirty flags for input elements whose value differs
    /// from their `value` content attribute.
    input_values: HashMap<NodeID, InputValueState>,
    /// UTF-16 selection offsets for text-entry inputs.
    input_selections: HashMap<NodeID, InputSelectionState>,
    /// Non-empty custom validity messages set on input elements.
    input_custom_validity: HashMap<NodeID, String>,
    /// Per-element scroll offsets set via `scrollTop`/`scrollLeft`.
    pub(crate) scroll_offsets: HashMap<(NodeID, crate::scroll::ScrollAxis), f64>,
    /// Live selectedness and dirtiness for option elements.
    option_selection: HashMap<NodeID, OptionSelectionState>,
    /// The element last passed to `Element.focus()`, retained until another
    /// focusable element is focused.
    ///
    /// Removing or detaching that element does not clear this field or fire
    /// `blur`. The next successful `focus()` skips `blur` when the recorded
    /// element is no longer connected.
    focused: Option<NodeID>,
    allow_inline_style_elements: bool,
    allow_inline_style_attributes: bool,
    /// The JavaScript `document` object and `customElements` registry this
    /// document is registered with, once a realm exposes it to scripts.
    pub(crate) script_bindings: Option<ScriptBindings>,
    /// Realm evaluator that host callbacks use so they see the same global
    /// environment as the page script that registered the document.
    pub(crate) event_evaluator: Option<ScriptEvaluator>,
    /// Browser callback told when a script inserts a `<script>` element into
    /// the connected document; see [`Document::set_script_insertion_hook`].
    script_insertion_hook: Option<ScriptInsertionHook>,
    /// Encoding, new-tab navigation, and text-control editing state; see
    /// [`control_state`].
    browsing: control_state::BrowsingState,
    /// Attached link sheets, CSSOM edits, and the style cache; see
    /// [`crate::style_sheets`].
    pub(crate) style_sheets: crate::style_sheets::StyleSheetState,
}

/// Browser callback run when a page script connects a `<script>` element to
/// the document, for example with `appendChild()` or `insertBefore()`.
///
/// It receives the element's script wrapper and node ID. The document lock is
/// not held during the call, and the realm is usually still evaluating the
/// script that inserted the element, so the hook must only use re-entrant
/// evaluation (see [`js::ScriptEvaluator::evaluate_script_reentrant`]).
#[derive(Clone)]
pub struct ScriptInsertionHook(pub ScriptInsertionCallback);

/// The function a [`ScriptInsertionHook`] calls with the inserted element's
/// script wrapper and node ID.
pub type ScriptInsertionCallback = Arc<dyn Fn(&Object, NodeID) + Send + Sync>;

impl std::fmt::Debug for ScriptInsertionHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ScriptInsertionHook")
    }
}

/// JavaScript objects that element bindings need to reach from a document:
/// the `document` object (for `ownerDocument`) and the custom element
/// registry (for wrapping elements the same way `document` methods do).
#[derive(Debug, Clone)]
pub(crate) struct ScriptBindings {
    pub(crate) document: Object,
    pub(crate) registry: Object,
    pub(crate) node_prototype: Object,
    pub(crate) node_list_prototype: Object,
    pub(crate) element_prototype: Object,
    pub(crate) document_prototype: Object,
    /// Prototypes of `HTMLElement`, its subclasses, and the other DOM
    /// interfaces below `Node`.
    pub(crate) interfaces: crate::dom_interfaces::DomInterfaces,
}

impl PartialEq for Document {
    fn eq(&self, other: &Self) -> bool {
        self.elements == other.elements
            && self.source_document == other.source_document
            && self.custom_element_nodes == other.custom_element_nodes
            && self.script_elements == other.script_elements
            && self.focused == other.focused
            && self.input_values == other.input_values
            && self.input_selections == other.input_selections
            && self.input_custom_validity == other.input_custom_validity
            && self.option_selection == other.option_selection
            && self.allow_inline_style_elements == other.allow_inline_style_elements
            && self.allow_inline_style_attributes == other.allow_inline_style_attributes
    }
}

impl Eq for Document {}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

impl Document {
    /// Borrows the current script-assigned value of a dirty input, if present.
    pub(crate) fn dirty_input_value(&self, node: NodeID) -> Option<&str> {
        self.input_values
            .get(&node)
            .filter(|state| state.dirty)
            .map(|state| state.value.as_str())
    }

    /// An empty document.
    pub fn new() -> Self {
        Self {
            elements: Vec::new(),
            source_document: Some(HTMLDocument::new()),
            event_target: Arc::default(),
            event_targets: Arc::default(),
            firing_submit_events: HashSet::new(),
            custom_element_nodes: HashSet::new(),
            script_elements: HashMap::new(),
            input_values: HashMap::new(),
            input_selections: HashMap::new(),
            input_custom_validity: HashMap::new(),
            scroll_offsets: HashMap::new(),
            option_selection: HashMap::new(),
            focused: None,
            allow_inline_style_elements: true,
            allow_inline_style_attributes: true,
            script_bindings: None,
            event_evaluator: None,
            script_insertion_hook: None,
            browsing: control_state::BrowsingState::default(),
            style_sheets: crate::style_sheets::StyleSheetState::default(),
        }
    }

    /// Installs the browser's handler for `<script>` elements that page
    /// scripts insert into the connected document.
    ///
    /// The hook runs after the element is connected (and after any custom
    /// element `connectedCallback`), whichever insertion API was used. It is
    /// not run for elements parsed from markup, including `innerHTML`, since
    /// those never had a script wrapper at insertion time. The browser is
    /// responsible for the "already started" flag: a moved element is
    /// reported again. Clones of this document share the hook.
    pub fn set_script_insertion_hook(&mut self, hook: ScriptInsertionHook) {
        self.script_insertion_hook = Some(hook);
    }

    /// Sets browser-owned permission for inline style elements and attributes.
    ///
    /// Both permissions default to allowed. Call this before exposing the
    /// document to JavaScript; the decisions are not exposed as page properties
    /// and are retained by document clones. Denied style elements are excluded
    /// from computed style even after DOM insertion. Denied style attributes
    /// are ignored during style calculation, and `setAttribute("style", ...)`
    /// becomes a no-op. This does not authorize external stylesheets or apply
    /// a Content Security Policy parser; the browser supplies these decisions.
    pub fn set_inline_style_policy(&mut self, allow_elements: bool, allow_attributes: bool) {
        self.allow_inline_style_elements = allow_elements;
        self.allow_inline_style_attributes = allow_attributes;
    }

    /// Whether inline `<style>` elements may apply, as set by
    /// [`Self::set_inline_style_policy`].
    pub(crate) fn allow_inline_style_elements(&self) -> bool {
        self.allow_inline_style_elements
    }

    /// Every element's computed style under the current DOM and style
    /// sheets; see [`crate::style_sheets`].
    pub(crate) fn computed_styles(&self) -> Arc<ComputedStyles> {
        let Some(source) = &self.source_document else {
            return Arc::default();
        };
        if self.allow_inline_style_attributes {
            return self.cascade(source);
        }
        let mut source = source.clone();
        for index in 0..source.get_nodes_count() {
            if let Some(node) = source.get_mut_node(NodeID::new(index))
                && let NodeKind::Element(element) = node.get_mut_kind()
            {
                element.remove_attribute("style".to_owned());
            }
        }
        self.cascade(&source)
    }

    /// Creates a script-visible document from the HTML document tree.
    pub fn from_html_document(document: &HTMLDocument) -> Self {
        Self {
            elements: collect_elements(document),
            source_document: Some(document.clone()),
            event_target: Arc::default(),
            event_targets: Arc::default(),
            firing_submit_events: HashSet::new(),
            custom_element_nodes: HashSet::new(),
            script_elements: HashMap::new(),
            input_values: HashMap::new(),
            input_selections: HashMap::new(),
            input_custom_validity: HashMap::new(),
            scroll_offsets: HashMap::new(),
            option_selection: HashMap::new(),
            focused: None,
            allow_inline_style_elements: true,
            allow_inline_style_attributes: true,
            script_bindings: None,
            event_evaluator: None,
            script_insertion_hook: None,
            browsing: control_state::BrowsingState::default(),
            style_sheets: crate::style_sheets::StyleSheetState::default(),
        }
    }

    /// Returns the HTML tree this document reads and mutates.
    ///
    /// Script DOM changes, such as `setAttribute()` and `appendChild()`, are
    /// applied to this tree, and its node IDs are the ones event dispatch and
    /// layout hit testing share. `None` only for a document that never had a
    /// tree, which [`Document::new`] and [`Document::from_html_document`]
    /// never produce.
    pub fn html_document(&self) -> Option<&HTMLDocument> {
        self.source_document.as_ref()
    }

    /// Returns this document node's DOM `textContent` value.
    ///
    /// The DOM Standard defines `textContent` for a `Document` as `null`, so
    /// this method returns `None`. Use [`HTMLDocument::text_content`] with an
    /// element or character-data node ID to retrieve text from a node.
    pub fn text_content(&self) -> Option<String> {
        self.source_document
            .as_ref()
            .and_then(|document| document.text_content(*document.get_root()))
    }

    /// Implements `document.createElement(localName)` for an HTML document.
    ///
    /// The returned element is detached until a later tree mutation appends
    /// it. Names are validated according to the DOM Standard and normalized
    /// to ASCII lowercase. Invalid names return `InvalidCharacterError`.
    /// This Rust API owns the created node in the document's private arena.
    /// JavaScript method bindings and custom-element options are not supported.
    pub fn create_element(&mut self, local_name: &str) -> JsResult<Element> {
        let document = self.source_document.get_or_insert_with(HTMLDocument::new);

        let node = document.create_element(local_name).map_err(|error| {
            log::debug!("createElement({local_name:?}) failed: {error}");
            JsError::new(error.to_string())
        })?;
        log::debug!("document.createElement({local_name:?})");

        let element = match document.get_node(node).map(|node| node.get_kind()) {
            Some(NodeKind::Element(element)) => element,
            _ => {
                log::error!("createElement({local_name:?}) produced a non-element node");
                return Err(JsError::new("created node is not an element"));
            }
        };

        Ok(Element {
            node,
            local_name: element.get_name().clone(),
            namespace: *element.get_namespace(),
            id_attr: None,
            attributes: element.get_attributes().clone(),
        })
    }

    /// `document.createElementNS(namespace, qualifiedName)`: creates a
    /// detached element in the HTML, SVG, or MathML namespace.
    ///
    /// Limitations: namespace prefixes are not modeled, so a prefix in
    /// `qualified_name` (`svg:rect`) is dropped; namespaces other than SVG
    /// and MathML (including `null`) create HTML-namespace elements.
    pub fn create_element_ns(
        &mut self,
        namespace: Option<&str>,
        qualified_name: &str,
    ) -> JsResult<Element> {
        let namespace = match namespace {
            Some("http://www.w3.org/2000/svg") => Namespace::Svg,
            Some("http://www.w3.org/1998/Math/MathML") => Namespace::MathMl,
            _ => Namespace::Html,
        };
        let local_name = qualified_name
            .split_once(':')
            .map_or(qualified_name, |(_, local)| local);
        let document = self.source_document.get_or_insert_with(HTMLDocument::new);
        let node = document
            .create_element_ns(local_name, namespace)
            .map_err(|error| JsError::new(error.to_string()))?;
        Ok(Element {
            node,
            local_name: local_name.to_owned(),
            namespace,
            id_attr: None,
            attributes: Vec::new(),
        })
    }

    /// `document.getElementById(id)`.
    ///
    pub fn get_element_by_id(&self, id: &str) -> Option<&Element> {
        self.elements
            .iter()
            .find(|element| element.id_attr.as_deref() == Some(id))
    }

    /// `document.getElementsByClassName(classNames)`.
    ///
    /// Splits `class_names` on ASCII whitespace and returns, in tree order,
    /// every element connected to the document whose `class` attribute
    /// contains all of those tokens. Matching is case-sensitive, as in a
    /// no-quirks document. An empty or all-whitespace argument matches
    /// nothing.
    ///
    /// Limitation: the DOM returns a live `HTMLCollection`; this returns a
    /// snapshot of the current tree, so later class or tree changes are not
    /// reflected in it.
    pub fn get_elements_by_class_name(&self, class_names: &str) -> Vec<Element> {
        let wanted: Vec<&str> = class_names.split_ascii_whitespace().collect();
        let Some(source) = &self.source_document else {
            return Vec::new();
        };
        if wanted.is_empty() {
            return Vec::new();
        }
        self.inclusive_descendant_elements(*source.get_root())
            .into_iter()
            .filter(|element| {
                let Some(class) = element
                    .attributes
                    .iter()
                    .find(|attribute| attribute.get_name() == "class")
                else {
                    return false;
                };
                let classes: Vec<&str> = class.get_value().split_ascii_whitespace().collect();
                wanted.iter().all(|token| classes.contains(token))
            })
            .collect()
    }

    pub(crate) fn element_snapshot(&self, node: NodeID) -> Option<Element> {
        let node_data = self.source_document.as_ref()?.get_node(node)?;
        let NodeKind::Element(element) = node_data.get_kind() else {
            return None;
        };
        let id_attr = element
            .get_attributes()
            .iter()
            .find(|attribute| attribute.get_name() == "id")
            .map(|attribute| attribute.get_value().clone());
        Some(Element {
            node,
            local_name: element.get_name().clone(),
            namespace: *element.get_namespace(),
            id_attr,
            attributes: element.get_attributes().clone(),
        })
    }

    /// The `document` and `customElements` objects this document is
    /// registered with, or `None` before registration.
    pub(crate) fn script_bindings(&self) -> Option<ScriptBindings> {
        self.script_bindings.clone()
    }

    /// The JavaScript object already handed to scripts for `node`, if any.
    pub(crate) fn cached_script_element(&self, node: NodeID) -> Option<Object> {
        self.script_elements.get(&node).cloned()
    }

    /// Remembers `object` as the script wrapper for `node`.
    ///
    /// A wrapper already recorded for `node` is kept and returned, so repeated
    /// reads of the same node stay identical (`===`).
    pub(crate) fn remember_script_node(&mut self, node: NodeID, object: Object) -> Object {
        if let Some(existing) = self.script_elements.get(&node) {
            return existing.clone();
        }
        self.script_elements.insert(node, object.clone());
        object
    }

    /// The element recorded by the last successful `Element.focus()` call.
    pub(crate) fn focused_element(&self) -> Option<NodeID> {
        self.focused
    }

    /// Records `node` as the document's focused element.
    pub(crate) fn set_focused_element(&mut self, node: Option<NodeID>) {
        self.focused = node;
    }

    fn mark_custom_element_upgraded(&mut self, node: NodeID) -> bool {
        self.custom_element_nodes.insert(node)
    }

    fn inclusive_descendant_elements(&self, root: NodeID) -> Vec<Element> {
        fn collect(document: &Document, node: NodeID, elements: &mut Vec<Element>) {
            let Some(source) = &document.source_document else {
                return;
            };
            let Some(node_data) = source.get_node(node) else {
                return;
            };
            if let NodeKind::Element(element) = node_data.get_kind() {
                let id_attr = element
                    .get_attributes()
                    .iter()
                    .find(|attribute| attribute.get_name() == "id")
                    .map(|attribute| attribute.get_value().clone());
                elements.push(Element {
                    node,
                    local_name: element.get_name().clone(),
                    namespace: *element.get_namespace(),
                    id_attr,
                    attributes: element.get_attributes().clone(),
                });
            }
            for child in node_data.get_children() {
                collect(document, *child, elements);
            }
        }

        let mut elements = Vec::new();
        collect(self, root, &mut elements);
        elements
    }

    pub(crate) fn is_connected(&self, node: NodeID) -> bool {
        let Some(document) = &self.source_document else {
            return false;
        };
        let mut current = node;
        while let Some(parent) = document
            .get_node(current)
            .and_then(|node| node.get_parent())
        {
            if parent == *document.get_root() {
                return true;
            }
            current = parent;
        }
        false
    }

    pub(crate) fn set_attribute(
        &mut self,
        node: NodeID,
        qualified_name: &str,
        value: &str,
    ) -> JsResult<Value> {
        if !self.allow_inline_style_attributes && qualified_name.eq_ignore_ascii_case("style") {
            return Ok(Value::Undefined);
        }
        log::debug!(
            "setAttribute {qualified_name:?} ({} bytes) bridged to the DOM",
            value.len()
        );
        {
            let document = self.source_document.get_or_insert_with(HTMLDocument::new);
            document
                .set_attribute(node, qualified_name, value)
                .map_err(|error| {
                    log::debug!("setAttribute {qualified_name:?} failed: {error}");
                    JsError::new(error.to_string())
                })?;
        }
        self.option_attribute_changed(node, qualified_name, true);
        self.input_attribute_changed(node, qualified_name, Some(value));
        self.elements = collect_elements(self.source_document.as_ref().unwrap());
        Ok(Value::Undefined)
    }

    /// Removes an attribute from an element and refreshes the element list.
    ///
    /// Returns `true` when the attribute was present. Name validation and
    /// HTML lowercasing follow [`HTMLDocument::remove_attribute`].
    pub(crate) fn remove_attribute(
        &mut self,
        node: NodeID,
        qualified_name: &str,
    ) -> JsResult<bool> {
        log::debug!("removeAttribute {qualified_name:?} bridged to the DOM");
        let removed = {
            let document = self.source_document.get_or_insert_with(HTMLDocument::new);
            document
                .remove_attribute(node, qualified_name)
                .map_err(|error| {
                    log::debug!("removeAttribute {qualified_name:?} failed: {error}");
                    JsError::new(error.to_string())
                })?
        };
        self.option_attribute_changed(node, qualified_name, false);
        if removed {
            self.input_attribute_changed(node, qualified_name, None);
        }
        self.elements = collect_elements(self.source_document.as_ref().unwrap());
        Ok(removed)
    }

    /// Returns an option's live selectedness, falling back to its initial
    /// `selected` attribute when no script mutation has created state.
    pub(crate) fn option_selected(&self, node: NodeID) -> bool {
        if let Some(state) = self.option_selection.get(&node) {
            return state.selected;
        }
        self.source_document
            .as_ref()
            .and_then(|document| document.get_node(node))
            .and_then(|node| match node.get_kind() {
                NodeKind::Element(element) if element.get_name() == "option" => Some(
                    element
                        .get_attributes()
                        .iter()
                        .any(|attribute| attribute.get_name() == "selected"),
                ),
                _ => None,
            })
            .unwrap_or(false)
    }

    /// Sets an option's live selectedness through the document mutation path.
    ///
    /// `dirty` is set when the caller is an IDL selectedness setter. Content
    /// attribute changes update clean options but never overwrite dirty state.
    pub(crate) fn set_option_selectedness(
        &mut self,
        node: NodeID,
        selected: bool,
        dirty: bool,
    ) -> JsResult<()> {
        let Some(document) = self.source_document.as_ref() else {
            return Ok(());
        };
        let is_option = document.get_node(node).is_some_and(|node| {
            matches!(node.get_kind(), NodeKind::Element(element) if element.get_name() == "option")
        });
        if !is_option {
            return Ok(());
        }
        let current = self.option_selected(node);
        let state = self
            .option_selection
            .entry(node)
            .or_insert(OptionSelectionState {
                selected: current,
                dirty: false,
            });
        state.selected = selected;
        state.dirty |= dirty;
        Ok(())
    }

    fn option_attribute_changed(&mut self, node: NodeID, name: &str, present: bool) {
        if !name.eq_ignore_ascii_case("selected") {
            return;
        }
        if let Some(state) = self.option_selection.get_mut(&node)
            && !state.dirty
        {
            state.selected = present;
        }
    }

    /// Returns an input's current value, applying the HTML input value mode
    /// and preserving the dirty value flag across attribute mutations.
    pub(crate) fn input_value(&mut self, node: NodeID) -> Option<String> {
        let (name, input_type, default) = self.input_details(node)?;
        if !is_value_mode_input(&input_type) {
            return Some(if matches!(input_type.as_str(), "checkbox" | "radio") {
                default.unwrap_or_else(|| "on".into())
            } else {
                default.unwrap_or_default()
            });
        }
        let state = self
            .input_values
            .entry(node)
            .or_insert_with(|| InputValueState {
                value: default.clone().unwrap_or_default(),
                dirty: false,
            });
        let _ = name;
        Some(state.value.clone())
    }

    /// Sets an input's value using the HTML input value mode. Value-mode
    /// inputs update only their current value and become dirty; default-mode
    /// inputs update their `value` content attribute.
    pub(crate) fn set_input_value(&mut self, node: NodeID, value: String) -> JsResult<()> {
        let Some((_name, input_type, _default)) = self.input_details(node) else {
            return Ok(());
        };
        if !is_value_mode_input(&input_type) {
            self.set_attribute(node, "value", &value)?;
            return Ok(());
        }
        self.input_values
            .insert(node, InputValueState { value, dirty: true });
        self.input_selections.remove(&node);
        Ok(())
    }

    /// Selects all UTF-16 code units in a text-entry input.
    pub(crate) fn select_input(&mut self, node: NodeID) -> Option<usize> {
        let value = self.input_value(node)?;
        let length = value.encode_utf16().count();
        self.input_selections.insert(
            node,
            InputSelectionState {
                start: 0,
                end: length,
            },
        );
        Some(length)
    }

    /// Returns an input's UTF-16 selection offsets.
    pub(crate) fn input_selection(&mut self, node: NodeID) -> Option<(usize, usize)> {
        let (_, input_type, _) = self.input_details(node)?;
        if !matches!(
            input_type.as_str(),
            "text" | "search" | "url" | "tel" | "email" | "password"
        ) {
            return None;
        }
        self.input_value(node)?;
        let selection = self
            .input_selections
            .entry(node)
            .or_insert(InputSelectionState { start: 0, end: 0 });
        Some((selection.start, selection.end))
    }

    /// Sets or clears an input's custom validity error message.
    pub(crate) fn set_input_custom_validity(&mut self, node: NodeID, message: String) {
        if message.is_empty() {
            self.input_custom_validity.remove(&node);
        } else {
            self.input_custom_validity.insert(node, message);
        }
    }

    /// Returns an input's custom validity error message, if set.
    pub(crate) fn input_custom_validity(&self, node: NodeID) -> Option<&str> {
        self.input_custom_validity.get(&node).map(String::as_str)
    }

    /// Restores an input's current value from its `value` content attribute
    /// and clears its dirty-value flag for the form reset algorithm.
    pub(crate) fn reset_input_value(&mut self, node: NodeID) {
        let Some((_name, input_type, default)) = self.input_details(node) else {
            return;
        };
        if is_value_mode_input(&input_type) {
            self.input_values.insert(
                node,
                InputValueState {
                    value: default.unwrap_or_default(),
                    dirty: false,
                },
            );
        } else {
            self.input_values.remove(&node);
        }
    }

    fn input_attribute_changed(&mut self, node: NodeID, name: &str, value: Option<&str>) {
        if !name.eq_ignore_ascii_case("value") {
            return;
        }
        let Some(state) = self.input_values.get_mut(&node) else {
            return;
        };
        if !state.dirty {
            state.value = value.unwrap_or_default().to_owned();
        }
    }

    fn input_details(&self, node: NodeID) -> Option<(String, String, Option<String>)> {
        let element = self.html_document()?.get_node(node)?;
        let NodeKind::Element(element) = element.get_kind() else {
            return None;
        };
        if element.get_name() != "input" {
            return None;
        }
        let input_type = element.get_attribute("type".into()).map_or_else(
            || "text".into(),
            |attribute| attribute.get_value().to_ascii_lowercase(),
        );
        let default = element
            .get_attribute("value".into())
            .map(|attribute| attribute.get_value().clone());
        Some((element.get_name().clone(), input_type, default))
    }

    /// Returns this document's child nodes serialized as an HTML fragment.
    ///
    /// This getter uses the HTML fragment serialization behavior implemented
    /// by the backing arena. The HTML Standard exposes `innerHTML` on elements
    /// and shadow roots rather than on `Document`; this document-level helper
    /// serializes the document's children for the browser's current API model.
    /// It does not parse or replace markup, and template contents, shadow roots,
    /// and complete namespace-specific serialization are not supported.
    pub fn inner_html(&self) -> String {
        self.source_document
            .as_ref()
            .map_or_else(String::new, HTMLDocument::inner_html)
    }

    /// Implements the DOM `Element.classList` getter for an element in this
    /// document. The returned live token list mutates the element's `class`
    /// attribute through the DOM Standard operations.
    pub fn class_list(&mut self, element: NodeID) -> JsResult<ClassList<'_>> {
        self.source_document
            .get_or_insert_with(HTMLDocument::new)
            .class_list(element)
            .map_err(|error| JsError::new(error.to_string()))
    }

    /// Removes an element node from this document's tree.
    ///
    /// The node and its descendants remain allocated and retain their stable
    /// IDs, but they are no longer reachable from the document root. Removing
    /// a detached node, the document root, or an invalid node ID is a no-op.
    pub fn remove(&mut self, node: NodeID) {
        let Some(document) = self.source_document.as_mut() else {
            return;
        };

        log::debug!("removing node from the DOM");
        document.remove(node);
        self.elements = collect_elements(document);
    }

    /// Returns a static snapshot of matching element descendants in tree order.
    ///
    /// The document itself is not a candidate, detached nodes are excluded,
    /// and each matching node is returned once even if multiple selectors in
    /// a selector list match it. An invalid or unsupported selector returns a
    /// [`SelectorError`], corresponding to the DOM `SyntaxError` exception.
    /// Selector support is the CSS engine's (see the `selector` module):
    /// compound, attribute, and combinator selectors and selector lists.
    pub fn query_selector_all(&self, selector: &str) -> Result<Vec<NodeID>, SelectorError> {
        log::debug!("querySelectorAll({selector:?})");
        let Some(document) = &self.source_document else {
            return Ok(Vec::new());
        };
        let matches =
            crate::selector::query_all(document, *document.get_root(), selector, self.focused)
                .inspect_err(|error| {
                    log::debug!("querySelectorAll({selector:?}) rejected: {error:?}");
                })?;
        log::debug!(
            "querySelectorAll({selector:?}) matched {} nodes",
            matches.len()
        );
        Ok(matches)
    }

    /// Appends an existing node from this document to the document's children.
    ///
    /// Returns `child` after a successful append, matching the DOM
    /// `Node.appendChild()` return value. If `child` already has a parent, it
    /// is moved from that parent before being appended. The document hierarchy
    /// rules are checked before changing the tree; invalid insertions return a
    /// [`DomException`]. The current DOM model supports existing node IDs only;
    /// it does not yet provide `DocumentFragment` or JavaScript `Node` values.
    pub fn append_child(&mut self, child: NodeID) -> Result<NodeID, DomException> {
        if self.source_document.is_none() {
            self.source_document = Some(HTMLDocument::new());
        }
        let source = self.source_document.as_ref().unwrap();
        let root = *source.get_root();
        let child_id = child;
        log::debug!("document.appendChild bridged to the DOM");
        let child_node = source.get_node(child_id).ok_or_else(|| {
            log::debug!("appendChild failed: child node not found");
            DomException::NotFoundError
        })?;

        if child_id == root || matches!(child_node.get_kind(), NodeKind::Document) {
            log::debug!("appendChild failed: cannot append a document node");
            return Err(DomException::HierarchyRequestError);
        }

        match child_node.get_kind() {
            NodeKind::Comment(_) | NodeKind::Element(_) | NodeKind::Doctype(_) => {}
            NodeKind::Text(_)
            | NodeKind::Document
            | NodeKind::DocumentFragment
            | NodeKind::None => {
                log::debug!("appendChild failed: node kind cannot be a document child");
                return Err(DomException::HierarchyRequestError);
            }
        }

        let root_node = source
            .get_node(root)
            .ok_or(DomException::HierarchyRequestError)?;
        if !matches!(root_node.get_kind(), NodeKind::Document) {
            return Err(DomException::HierarchyRequestError);
        }

        for sibling in root_node
            .get_children()
            .iter()
            .copied()
            .filter(|sibling| *sibling != child_id)
        {
            let Some(sibling) = source.get_node(sibling) else {
                return Err(DomException::HierarchyRequestError);
            };
            match (child_node.get_kind(), sibling.get_kind()) {
                (NodeKind::Element(_), NodeKind::Element(_))
                | (NodeKind::Doctype(_), NodeKind::Doctype(_))
                | (NodeKind::Doctype(_), NodeKind::Element(_)) => {
                    log::debug!("appendChild failed: document would have duplicate children");
                    return Err(DomException::HierarchyRequestError);
                }
                _ => {}
            }
        }

        if let Some(parent) = child_node.get_parent() {
            let Some(parent_node) = source.get_node(parent) else {
                return Err(DomException::NotFoundError);
            };
            if !parent_node.get_children().contains(&child_id) {
                return Err(DomException::NotFoundError);
            }
        }

        let document = self.source_document.as_mut().unwrap();
        document.append_child(root, child_id);
        self.elements = collect_elements(document);
        log::debug!(
            "appendChild done; document has {} elements",
            self.elements.len()
        );

        Ok(child)
    }
}

fn upgrade_element(
    document: &mut Document,
    registry: &Object,
    element: &Element,
    object: &Object,
) -> JsResult<Option<Vec<(String, String)>>> {
    let Some(Value::Function(get)) = registry.get("get") else {
        return Ok(None);
    };
    let Value::Function(constructor) = get.call(&[Value::String(element.local_name.clone())])?
    else {
        return Ok(None);
    };
    if !document.mark_custom_element_upgraded(element.node) {
        return Ok(None);
    }
    object.set("__customElementUpgraded", Value::Boolean(true));
    if let Some(Value::Object(prototype)) = constructor.get_own_property("prototype") {
        if let Some(bindings) = document.script_bindings() {
            let mut tail = prototype.clone();
            let mut has_node_base = false;
            loop {
                if tail == bindings.element_prototype || tail == bindings.node_prototype {
                    has_node_base = true;
                    break;
                }
                match tail.prototype() {
                    Some(parent) => tail = parent,
                    None => break,
                }
            }
            if !has_node_base {
                tail.set_prototype(Some(bindings.element_prototype));
            }
        }
        object.set_prototype(Some(prototype));
    }
    if constructor.is_bytecode_function() {
        match constructor.construct(&[])? {
            Value::Object(instance) | Value::Array(instance) => {
                for key in instance.keys() {
                    if let Some(value) = instance.get_own(&key) {
                        object.set(key, value);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(Some(
        element
            .attributes
            .iter()
            .map(|attribute| (attribute.get_name().clone(), attribute.get_value().clone()))
            .collect(),
    ))
}

pub(crate) fn script_element_object(
    document: &Arc<Mutex<Document>>,
    registry: &Object,
    element: Element,
) -> JsResult<Object> {
    let existing = document.lock().unwrap().cached_script_element(element.node);
    let object = match existing {
        Some(object) => object,
        None => {
            let object = element_object(element.clone(), document.clone());
            document
                .lock()
                .unwrap()
                .remember_script_node(element.node, object)
        }
    };
    let (attributes, connected) = {
        let mut document_state = document.lock().unwrap();
        let attributes = upgrade_element(&mut document_state, registry, &element, &object)?;
        let connected = attributes.is_some() && document_state.is_connected(element.node);
        (attributes, connected)
    };
    if let Some(attributes) = attributes {
        for (name, value) in attributes {
            let evaluator = document.lock().unwrap().event_evaluator.clone();
            invoke_attribute_changed_callback(
                &object,
                &name,
                None,
                Some(value),
                evaluator.as_ref(),
            );
        }
        if connected {
            let evaluator = document.lock().unwrap().event_evaluator.clone();
            invoke_lifecycle_callback(&object, "connectedCallback", evaluator.as_ref());
        }
    }
    Ok(object)
}

/// Runs the browser's script insertion hook when `element` is a connected
/// HTML `<script>` element. Callers must not hold the document lock.
pub(crate) fn notify_script_connected(document: &Arc<Mutex<Document>>, element: &Object) {
    let Some(Value::Number(id)) = element.get("__nodeId") else {
        return;
    };
    let node = NodeID::new(id as usize);
    let hook = {
        let document = document.lock().unwrap_or_else(PoisonError::into_inner);
        let is_script = document
            .html_document()
            .and_then(|source| source.get_node(node))
            .is_some_and(|data| match data.get_kind() {
                NodeKind::Element(element) => {
                    element.get_name() == "script"
                        && *element.get_namespace() == html::Namespace::Html
                }
                _ => false,
            });
        if !is_script || !document.is_connected(node) {
            return;
        }
        document.script_insertion_hook.clone()
    };
    if let Some(hook) = hook {
        (hook.0)(element, node);
    }
}

pub(crate) fn collect_elements(document: &HTMLDocument) -> Vec<Element> {
    fn collect(document: &HTMLDocument, parent: NodeID, elements: &mut Vec<Element>) {
        let Some(node) = document.get_node(parent) else {
            return;
        };

        for child in node.get_children() {
            if let Some(node) = document.get_node(*child) {
                if let NodeKind::Element(element) = node.get_kind() {
                    let id_attr = element
                        .get_attributes()
                        .iter()
                        .find(|attribute| attribute.get_name() == "id")
                        .map(|attribute| attribute.get_value().clone());
                    elements.push(Element {
                        node: *child,
                        local_name: element.get_name().clone(),
                        namespace: *element.get_namespace(),
                        id_attr,
                        attributes: element.get_attributes().clone(),
                    });
                }
                collect(document, *child, elements);
            }
        }
    }

    let mut elements = Vec::new();
    collect(document, *document.get_root(), &mut elements);
    elements
}

#[cfg(test)]
mod tests {
    use html::{Attribute, ElementData, HTMLDocument, Namespace, NodeID, NodeKind, parse_raw_html};

    use super::*;
    use crate::dom_exception::DomException;

    #[test]
    fn window_document_is_the_same_object_as_the_document_global() {
        let document = Document::from_html_document(&parse_raw_html("<main id='app'></main>"));
        let mut realm = Realm::new();
        register_document(&mut realm, document).unwrap();

        assert_eq!(
            realm.evaluate_script("window.document === document"),
            Ok(Value::Boolean(true))
        );
        assert_eq!(
            realm.evaluate_script("window.document.getElementById('app') !== null"),
            Ok(Value::Boolean(true))
        );
        assert_eq!(
            realm.evaluate_script("window.document = null; window.document === document"),
            Ok(Value::Boolean(true))
        );
    }

    #[test]
    fn get_computed_style_exposes_cascaded_and_inline_values() {
        let document = Document::from_html_document(&parse_raw_html(
            "<style>#target { color: red; margin: 1px 2px; }</style><div id='target' style='color: blue; font-size: 2em'></div>",
        ));
        let mut realm = Realm::new();
        register_document(&mut realm, document).unwrap();

        assert_eq!(
            realm.evaluate_script(
                "(() => { const target = document.getElementById('target'); const style = window.getComputedStyle(target); const before = style.color === 'blue' && style.marginTop === '1px' && style.getPropertyValue('margin-left') === '2px' && style.fontSize === '32px' && style.cssText === ''; target.setAttribute('style', 'color: green'); return before && style.color === 'green'; })()",
            ),
            Ok(Value::Boolean(true))
        );
    }

    #[test]
    fn get_computed_style_rejects_invalid_elements_and_pseudo_elements() {
        let document = Document::from_html_document(&parse_raw_html("<div id='target'></div>"));
        let mut realm = Realm::new();
        register_document(&mut realm, document).unwrap();

        assert!(
            realm
                .evaluate_script("window.getComputedStyle({})")
                .is_err()
        );
        assert!(
            realm
                .evaluate_script(
                    "window.getComputedStyle(document.getElementById('target'), '::before')"
                )
                .is_err()
        );
    }

    #[test]
    fn empty_document_has_no_element_by_id() {
        assert_eq!(Document::new().get_element_by_id("main"), None);
    }

    #[test]
    fn document_text_content_is_null_per_dom_standard() {
        let empty = Document::new();
        assert_eq!(empty.text_content(), None);

        let parsed = Document::from_html_document(&parse_raw_html("<main>document text</main>"));
        assert_eq!(parsed.text_content(), None);
    }

    #[test]
    fn document_get_element_by_id_uses_tree_order_and_exact_matching() {
        let html_document = parse_raw_html(
            "<section id='target'><span id='nested'></span></section><p id='nested'></p>",
        );
        let document = Document::from_html_document(&html_document);

        let element = document
            .get_element_by_id("nested")
            .expect("nested element");
        assert_eq!(element.node.get(), 2);
        assert_eq!(document.get_element_by_id("NESTED"), None);
    }

    #[test]
    fn document_get_elements_by_class_name_requires_every_token_in_tree_order() {
        let html_document = parse_raw_html(
            "<div class='card wide' id='a'><p class='wide  card x' id='b'></p></div>\
             <span class='card' id='c'></span><i class='Card wide' id='d'></i>",
        );
        let document = Document::from_html_document(&html_document);
        let ids = |names: &str| {
            document
                .get_elements_by_class_name(names)
                .into_iter()
                .map(|element| element.id_attr.unwrap_or_default())
                .collect::<Vec<_>>()
        };

        assert_eq!(ids("card"), ["a", "b", "c"]);
        assert_eq!(ids(" wide\tcard "), ["a", "b"]);
        assert_eq!(ids("Card"), ["d"]);
        assert!(ids("").is_empty());
        assert!(ids("   ").is_empty());
        assert!(ids("missing").is_empty());
    }

    #[test]
    fn get_elements_by_class_name_is_exposed_to_scripts() {
        let document = Document::from_html_document(&parse_raw_html(
            "<ul><li class='item' id='one'></li><li class='item done' id='two'></li></ul>",
        ));
        let mut realm = Realm::new();
        register_document(&mut realm, document).unwrap();

        assert_eq!(
            realm.evaluate_script("document.getElementsByClassName('item').length"),
            Ok(Value::Number(2.0))
        );
        assert_eq!(
            realm.evaluate_script(
                "const done = document.getElementsByClassName('done item'); \
                 done.length + ':' + done[0].getAttribute('id')"
            ),
            Ok(Value::String("1:two".into()))
        );
        assert_eq!(
            realm.evaluate_script(
                "document.getElementsByClassName('item')[0] === document.getElementById('one')"
            ),
            Ok(Value::Boolean(true))
        );
        assert_eq!(
            realm.evaluate_script(
                "document.getElementById('one').setAttribute('class', 'other'); \
                 document.getElementsByClassName('item').length"
            ),
            Ok(Value::Number(1.0))
        );
    }

    #[test]
    fn create_element_lowercases_and_returns_a_detached_html_element() {
        let mut document = Document::new();

        let element = document.create_element("CuStOm-Widget").unwrap();

        assert_eq!(element.local_name, "custom-widget");
        assert_eq!(element.node.get(), 1);
        assert_eq!(element.id_attr, None);
    }

    #[test]
    fn create_element_rejects_invalid_local_names() {
        let mut document = Document::new();

        for name in ["", "1div", "div name", "div/name", "div>"] {
            assert_eq!(
                document.create_element(name).unwrap_err().to_string(),
                "InvalidCharacterError",
                "expected {name:?} to be rejected"
            );
        }
    }

    #[test]
    fn created_elements_preserve_parsed_nodes_and_stay_out_of_queries() {
        let mut document =
            Document::from_html_document(&parse_raw_html("<div id='existing'></div>"));
        let first = document.create_element("DIV").unwrap();
        let second = document.create_element("span").unwrap();
        assert_eq!(first.node, NodeID::new(2));
        assert_eq!(second.node, NodeID::new(3));
        assert_eq!(
            document.query_selector_all("*").unwrap(),
            vec![NodeID::new(1)]
        );
        assert_eq!(
            document.get_element_by_id("existing").unwrap().node,
            NodeID::new(1)
        );
        let source = document.source_document.as_ref().unwrap();
        assert_eq!(source.get_node(NodeID::new(2)).unwrap().get_parent(), None);
        assert_eq!(source.get_node(NodeID::new(3)).unwrap().get_parent(), None);
    }

    #[test]
    fn document_remove_detaches_the_node_from_queries() {
        let html_document =
            parse_raw_html("<section><span id='target'></span></section><p id='other'></p>");
        let mut document = Document::from_html_document(&html_document);
        let section = NodeID::new(1);

        document.remove(section);

        assert_eq!(document.get_element_by_id("target"), None);
        assert_eq!(
            document.get_element_by_id("other").unwrap().node,
            NodeID::new(3)
        );
        assert_eq!(document.query_selector_all("span").unwrap(), Vec::new());
    }

    #[test]
    fn document_remove_of_detached_or_root_nodes_is_a_no_op() {
        let html_document = parse_raw_html("<div id='target'></div>");
        let mut document = Document::from_html_document(&html_document);

        document.remove(NodeID::new(99));
        document.remove(NodeID::new(0));

        assert!(document.get_element_by_id("target").is_some());
    }

    #[test]
    fn document_query_selector_all_returns_matching_descendants_in_tree_order() {
        let html_document = parse_raw_html(
            "<main><article class='post target'><span class='target'></span></article><p class='target'></p></main>",
        );
        let document = Document::from_html_document(&html_document);

        assert_eq!(
            document.query_selector_all(".target, article").unwrap(),
            vec![NodeID::new(2), NodeID::new(3), NodeID::new(4)]
        );
        assert_eq!(
            document.query_selector_all("*").unwrap(),
            vec![
                NodeID::new(1),
                NodeID::new(2),
                NodeID::new(3),
                NodeID::new(4)
            ]
        );
    }

    #[test]
    fn document_query_selector_all_rejects_invalid_selectors() {
        let document = Document::from_html_document(&parse_raw_html("<div></div>"));

        assert!(document.query_selector_all("").is_err());
        assert!(document.query_selector_all("div,").is_err());
        assert_eq!(document.query_selector_all(".missing").unwrap(), Vec::new());
    }

    #[test]
    fn document_append_child_adds_a_detached_element_and_returns_its_id() {
        let mut html_document = HTMLDocument::new();
        let html_child = html_document.push_node(NodeKind::Element(ElementData::new(
            "main".into(),
            Namespace::Html,
            vec![Attribute::new("id".into(), "appended".into())],
        )));
        let mut document = Document::from_html_document(&html_document);
        let child = html_child;

        assert_eq!(document.append_child(child), Ok(child));
        let source = document.source_document.as_ref().unwrap();
        assert_eq!(
            source.get_node(*source.get_root()).unwrap().get_children(),
            &vec![html_child]
        );
        assert_eq!(document.get_element_by_id("appended").unwrap().node, child);
    }

    #[test]
    fn document_append_child_moves_a_child_from_its_old_parent() {
        let mut html_document = HTMLDocument::new();
        let element = html_document.push_node(NodeKind::Element(ElementData::new(
            "main".into(),
            Namespace::Html,
            Vec::new(),
        )));
        let comment = html_document.push_node(NodeKind::Comment("move me".into()));
        html_document.append_child(*html_document.get_root(), element);
        html_document.append_child(element, comment);
        let mut document = Document::from_html_document(&html_document);
        let comment_id = comment;

        assert_eq!(document.append_child(comment_id), Ok(comment_id));
        let source = document.source_document.as_ref().unwrap();
        assert_eq!(
            source.get_node(element).unwrap().get_children(),
            &Vec::new()
        );
        assert_eq!(
            source.get_node(*source.get_root()).unwrap().get_children(),
            &vec![element, comment]
        );
        assert_eq!(
            source.get_node(comment).unwrap().get_parent(),
            Some(*source.get_root())
        );
    }

    #[test]
    fn document_append_child_rejects_invalid_hierarchy_without_mutating_the_tree() {
        let mut html_document = HTMLDocument::new();
        let existing_element = html_document.push_node(NodeKind::Element(ElementData::new(
            "main".into(),
            Namespace::Html,
            Vec::new(),
        )));
        let second_element = html_document.push_node(NodeKind::Element(ElementData::new(
            "aside".into(),
            Namespace::Html,
            Vec::new(),
        )));
        html_document.append_child(*html_document.get_root(), existing_element);
        let mut document = Document::from_html_document(&html_document);
        let before = document.source_document.clone();

        assert_eq!(
            document.append_child(second_element),
            Err(DomException::HierarchyRequestError)
        );
        assert_eq!(document.source_document, before);
    }

    #[test]
    fn document_append_child_reports_unknown_node_ids() {
        let mut document = Document::new();

        assert_eq!(
            document.append_child(NodeID::new(99)),
            Err(DomException::NotFoundError)
        );
    }

    #[test]
    fn document_inner_html_serializes_its_children() {
        let html_document = parse_raw_html(
            "<!doctype html><main id=\"content\"><p>A &amp; B</p><!-- note --><br></main>",
        );
        let document = Document::from_html_document(&html_document);

        assert_eq!(
            document.inner_html(),
            "<!DOCTYPE html><main id=\"content\"><p>A &amp; B</p><!-- note --><br></main>"
        );
    }

    #[test]
    fn inline_style_policy_blocks_existing_and_dynamic_dom_styles() {
        let mut document = Document::from_html_document(&parse_raw_html(
            "<main id='root'><style>#target { color: red; }</style><p id='target' style='color: green'>text</p></main>",
        ));
        document.set_inline_style_policy(false, false);
        assert_eq!(document, document.clone());
        let mut realm = Realm::new();
        register_document(&mut realm, document).unwrap();
        assert_eq!(realm.evaluate_script(
            "var target = document.getElementById('target'); var before = window.getComputedStyle(target).color; var sheet = document.createElement('style'); sheet.textContent = '#target { color: blue; }'; document.getElementById('root').appendChild(sheet); target.setAttribute('style', 'color: purple'); before !== 'red' && before !== 'green' && window.getComputedStyle(target).color === before && target.getAttribute('style') === 'color: green'"
        ), Ok(Value::Boolean(true)));
    }

    #[test]
    fn style_element_and_attribute_permissions_are_independent() {
        let mut document = Document::from_html_document(&parse_raw_html(
            "<main id='root'><style>#target { color: red; }</style><p id='target'>text</p></main>",
        ));
        document.set_inline_style_policy(false, true);
        let mut realm = Realm::new();
        register_document(&mut realm, document).unwrap();
        assert_eq!(realm.evaluate_script(
            "var target = document.getElementById('target'); var before = window.getComputedStyle(target).color; target.setAttribute('style', 'color: green'); before !== 'red' && window.getComputedStyle(target).color === 'green'"
        ), Ok(Value::Boolean(true)));
    }
}
