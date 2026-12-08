//! `Document` attributes and collections beyond the core tree methods:
//! `documentElement`, `head`, `title`, `querySelector()`/`querySelectorAll()`,
//! the page visibility members, `referrer`,
//! `cookie`, the `images`/`forms`/`links`/`scripts`/`embeds` collections,
//! and named access such as `document.f` for `<form name="f">`.
//!
//! Limitations:
//! - Collections are snapshots taken when the property is read, not live
//!   `HTMLCollection`s; read the property again after DOM changes.
//! - The page is always reported as visible and not prerendering.
//! - `referrer` is always the empty string because navigations do not yet
//!   carry a referrer into the document.
//! - `cookie` is an in-memory jar private to this document object: it parses
//!   `name=value` pairs, honors `max-age<=0`/past `expires` deletion, and
//!   ignores other attributes. It is not connected to the HTTP cookie jar.
//! - Setting `title` updates an existing `<title>` element only; when the
//!   document has none, the assignment is ignored.

use std::sync::{Arc, Mutex};

use html::{HTMLDocument, NodeID, NodeKind};
use js::{JsError, JsResult, Object, Value};

use crate::document::Document;
use crate::element::wrap_element;

/// Installs the members described in the module documentation on the
/// script `document` object for `document`.
pub(crate) fn install(object: &Object, document: &Arc<Mutex<Document>>) {
    install_tree_accessors(object, document);
    install_queries(object, document);
    install_state(object);
    install_collections(object, document);
    install_cookie(object);
    install_named_access(object, document);
    let (target, evaluator) = {
        let locked = document.lock().unwrap();
        (locked.event_target.clone(), locked.event_evaluator.clone())
    };
    crate::event_handler::define_handlers(
        object,
        &crate::event_handler::HandlerContext::new(target, evaluator),
        crate::event_handler::GLOBAL_EVENT_HANDLERS,
    );
}

/// Element children of `node` in tree order.
fn element_children(source: &HTMLDocument, node: NodeID) -> Vec<NodeID> {
    source
        .get_node(node)
        .map(|entry| {
            entry
                .get_children()
                .iter()
                .copied()
                .filter(|child| {
                    source
                        .get_node(*child)
                        .is_some_and(|child| matches!(child.get_kind(), NodeKind::Element(_)))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn local_name(source: &HTMLDocument, node: NodeID) -> Option<&str> {
    match source.get_node(node)?.get_kind() {
        NodeKind::Element(element) => Some(element.get_name().as_str()),
        _ => None,
    }
}

fn attribute(source: &HTMLDocument, node: NodeID, name: &str) -> Option<String> {
    match source.get_node(node)?.get_kind() {
        NodeKind::Element(element) => element
            .get_attributes()
            .iter()
            .find(|attribute| attribute.get_name() == name)
            .map(|attribute| attribute.get_value().clone()),
        _ => None,
    }
}

/// The document element: the first element child of the document node.
fn document_element(source: &HTMLDocument) -> Option<NodeID> {
    element_children(source, *source.get_root())
        .into_iter()
        .next()
}

/// The first child of the document element with local name `name`.
fn document_element_child(source: &HTMLDocument, name: &str) -> Option<NodeID> {
    let root = document_element(source)?;
    element_children(source, root)
        .into_iter()
        .find(|child| local_name(source, *child) == Some(name))
}

/// Every connected element in tree order.
fn elements_in_tree_order(source: &HTMLDocument) -> Vec<NodeID> {
    let mut found = Vec::new();
    let mut stack = vec![*source.get_root()];
    while let Some(node) = stack.pop() {
        let Some(entry) = source.get_node(node) else {
            continue;
        };
        if matches!(entry.get_kind(), NodeKind::Element(_)) {
            found.push(node);
        }
        stack.extend(entry.get_children().iter().rev().copied());
    }
    found
}

/// The first `<title>` element in tree order.
fn title_element(source: &HTMLDocument) -> Option<NodeID> {
    elements_in_tree_order(source)
        .into_iter()
        .find(|node| local_name(source, *node) == Some("title"))
}

fn wrap_optional(document: &Arc<Mutex<Document>>, node: Option<NodeID>) -> JsResult<Value> {
    match node {
        Some(node) => wrap_element(document, node),
        None => Ok(Value::Null),
    }
}

fn install_tree_accessors(object: &Object, document: &Arc<Mutex<Document>>) {
    for (property, kind) in [("documentElement", None), ("head", Some("head"))] {
        let getter_document = Arc::clone(document);
        object.define_accessor(
            property,
            Arc::new(move || {
                let node = {
                    let locked = getter_document.lock().unwrap();
                    locked.html_document().and_then(|source| match kind {
                        None => document_element(source),
                        Some(name) => document_element_child(source, name),
                    })
                };
                wrap_optional(&getter_document, node)
            }),
            None,
        );
    }

    let title_document = Arc::clone(document);
    let title_set_document = Arc::clone(document);
    object.define_accessor(
        "title",
        Arc::new(move || {
            let locked = title_document.lock().unwrap();
            let text = locked
                .html_document()
                .and_then(|source| title_element(source).and_then(|node| source.text_content(node)))
                .unwrap_or_default();
            // Strip and collapse ASCII whitespace, as the HTML Standard does.
            Ok(Value::String(
                text.split_ascii_whitespace().collect::<Vec<_>>().join(" "),
            ))
        }),
        Some(Arc::new(move |value| {
            let title = {
                let locked = title_set_document.lock().unwrap();
                locked.html_document().and_then(title_element)
            };
            let Some(title) = title else {
                log::debug!("document.title set without a <title> element; ignored");
                return Ok(());
            };
            match wrap_element(&title_set_document, title)? {
                Value::Object(element) => {
                    element.set_property("textContent", Value::String(value.to_string()))
                }
                _ => Ok(()),
            }
        })),
    );
}

fn install_queries(object: &Object, document: &Arc<Mutex<Document>>) {
    let first_document = Arc::clone(document);
    object.set_method(
        "querySelector",
        Arc::new(move |arguments| {
            let selector = selector_argument(arguments, "querySelector")?;
            let first = first_document
                .lock()
                .unwrap()
                .query_selector_all(&selector)
                .map_err(|error| JsError::new(format!("SyntaxError: {error}")))?
                .into_iter()
                .next();
            wrap_optional(&first_document, first)
        }),
    );
    let all_document = Arc::clone(document);
    object.set_method(
        "querySelectorAll",
        Arc::new(move |arguments| {
            let selector = selector_argument(arguments, "querySelectorAll")?;
            let matches = all_document
                .lock()
                .unwrap()
                .query_selector_all(&selector)
                .map_err(|error| JsError::new(format!("SyntaxError: {error}")))?;
            // A static array stands in for the static `NodeList`.
            let list = Object::new();
            for (index, node) in matches.iter().enumerate() {
                list.set(index.to_string(), wrap_element(&all_document, *node)?);
            }
            list.set("length", Value::Number(matches.len() as f64));
            Ok(Value::Array(list))
        }),
    );
}

fn selector_argument(arguments: &[Value], method: &str) -> JsResult<String> {
    arguments
        .first()
        .map(Value::to_string)
        .ok_or_else(|| JsError::new(format!("TypeError: Document.{method}() expects a selector")))
}

fn install_state(object: &Object) {
    object.set_read_only("hidden", Value::Boolean(false));
    object.set_read_only("visibilityState", Value::String("visible".into()));
    object.set_read_only("prerendering", Value::Boolean(false));
    object.set_read_only("referrer", Value::String(String::new()));
    object.set_read_only("compatMode", Value::String("CSS1Compat".into()));
    object.set_read_only("characterSet", Value::String("UTF-8".into()));
    object.set_method("hasFocus", Arc::new(|_| Ok(Value::Boolean(true))));
}

/// Describes which elements a document collection contains.
type CollectionFilter = fn(&HTMLDocument, NodeID, &str) -> bool;

const COLLECTIONS: &[(&str, CollectionFilter)] = &[
    ("images", |_, _, name| name == "img"),
    ("forms", |_, _, name| name == "form"),
    ("scripts", |_, _, name| name == "script"),
    ("embeds", |_, _, name| name == "embed"),
    ("plugins", |_, _, name| name == "embed"),
    ("links", |source, node, name| {
        matches!(name, "a" | "area") && attribute(source, node, "href").is_some()
    }),
    ("anchors", |source, node, name| {
        name == "a" && attribute(source, node, "name").is_some()
    }),
];

fn install_collections(object: &Object, document: &Arc<Mutex<Document>>) {
    for (property, filter) in COLLECTIONS {
        let getter_document = Arc::clone(document);
        let filter = *filter;
        object.define_accessor(
            *property,
            Arc::new(move || {
                let entries: Vec<(NodeID, Option<String>, Option<String>)> = {
                    let locked = getter_document.lock().unwrap();
                    let Some(source) = locked.html_document() else {
                        return Ok(Value::Array(collection(Vec::new())));
                    };
                    elements_in_tree_order(source)
                        .into_iter()
                        .filter(|node| {
                            local_name(source, *node)
                                .is_some_and(|name| filter(source, *node, name))
                        })
                        .map(|node| {
                            (
                                node,
                                attribute(source, node, "id"),
                                attribute(source, node, "name"),
                            )
                        })
                        .collect()
                };
                let mut items = Vec::with_capacity(entries.len());
                for (node, id, name) in entries {
                    items.push((wrap_element(&getter_document, node)?, id, name));
                }
                Ok(Value::Array(collection(items)))
            }),
            None,
        );
    }
}

/// Builds a snapshot `HTMLCollection`-like array with `item()`,
/// `namedItem()`, and named properties for each element's `id` and `name`.
fn collection(items: Vec<(Value, Option<String>, Option<String>)>) -> Object {
    let list = Object::new();
    let mut named: Vec<(String, Value)> = Vec::new();
    for (index, (element, id, name)) in items.iter().enumerate() {
        list.set(index.to_string(), element.clone());
        for key in [id, name].into_iter().flatten() {
            if !key.is_empty() && !named.iter().any(|(existing, _)| existing == key) {
                named.push((key.clone(), element.clone()));
            }
        }
    }
    list.set("length", Value::Number(items.len() as f64));
    let elements: Vec<Value> = items.into_iter().map(|(element, _, _)| element).collect();
    list.set_method(
        "item",
        Arc::new(move |arguments| {
            let index = match arguments.first() {
                Some(Value::Number(index)) if *index >= 0.0 => *index as usize,
                Some(Value::String(index)) => index.parse().unwrap_or(usize::MAX),
                None => 0,
                _ => usize::MAX,
            };
            Ok(elements.get(index).cloned().unwrap_or(Value::Null))
        }),
    );
    let named_items = named.clone();
    list.set_method(
        "namedItem",
        Arc::new(move |arguments| {
            let key = arguments.first().map(Value::to_string).unwrap_or_default();
            Ok(named_items
                .iter()
                .find(|(name, _)| *name == key)
                .map_or(Value::Null, |(_, element)| element.clone()))
        }),
    );
    for (name, element) in named {
        if !list.contains_key(&name) {
            list.set(name, element);
        }
    }
    list
}

/// One cookie stored by [`install_cookie`].
struct Cookie {
    name: String,
    value: String,
}

fn install_cookie(object: &Object) {
    let jar: Arc<Mutex<Vec<Cookie>>> = Arc::default();
    let read_jar = Arc::clone(&jar);
    object.define_accessor(
        "cookie",
        Arc::new(move || {
            let jar = read_jar.lock().unwrap();
            Ok(Value::String(
                jar.iter()
                    .map(|cookie| {
                        if cookie.name.is_empty() {
                            cookie.value.clone()
                        } else {
                            format!("{}={}", cookie.name, cookie.value)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("; "),
            ))
        }),
        Some(Arc::new(move |value| {
            set_cookie(&mut jar.lock().unwrap(), &value.to_string());
            Ok(())
        })),
    );
}

/// Applies one `document.cookie = "..."` assignment to `jar`.
fn set_cookie(jar: &mut Vec<Cookie>, text: &str) {
    let mut parts = text.split(';');
    let pair = parts.next().unwrap_or_default();
    let (name, value) = match pair.split_once('=') {
        Some((name, value)) => (name.trim(), value.trim()),
        None => ("", pair.trim()),
    };
    let expired = parts.any(|attribute| {
        let (key, value) = attribute.split_once('=').unwrap_or((attribute, ""));
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim();
        (key == "max-age" && value.parse::<f64>().is_ok_and(|age| age <= 0.0))
            || (key == "expires" && expires_in_past(value))
    });
    jar.retain(|cookie| cookie.name != name);
    if !expired {
        jar.push(Cookie {
            name: name.to_owned(),
            value: value.to_owned(),
        });
    }
}

/// Whether an `expires` attribute names a year before 2000, the form pages
/// use to delete cookies (`Thu, 01 Jan 1970 00:00:00 GMT`). Other dates are
/// treated as in the future because no date parser is available here.
fn expires_in_past(value: &str) -> bool {
    value
        .split(|character: char| !character.is_ascii_digit())
        .filter_map(|part| {
            (part.len() == 4)
                .then(|| part.parse::<u32>().ok())
                .flatten()
        })
        .any(|year| year < 2000)
}

/// Element names whose `name` attribute is exposed as a named property of
/// the document (HTML Standard, "Document" supported property names). The
/// `id` of `img` elements that also have a `name` is exposed too.
fn is_document_named_element(local_name: &str) -> bool {
    matches!(local_name, "embed" | "form" | "iframe" | "img" | "object")
}

fn install_named_access(object: &Object, document: &Arc<Mutex<Document>>) {
    let named_document = Arc::clone(document);
    object.set_property_hooks(
        Arc::new(move |property| {
            let matches: Vec<NodeID> = {
                // Host code may read a missing property of `document` while
                // it holds the document lock; named access then finds
                // nothing rather than deadlocking.
                let Ok(locked) = named_document.try_lock() else {
                    return Ok(None);
                };
                let Some(source) = locked.html_document() else {
                    return Ok(None);
                };
                elements_in_tree_order(source)
                    .into_iter()
                    .filter(|node| {
                        let Some(name) = local_name(source, *node) else {
                            return false;
                        };
                        if !is_document_named_element(name) {
                            return false;
                        }
                        attribute(source, *node, "name").as_deref() == Some(property)
                            || (matches!(name, "img" | "object")
                                && attribute(source, *node, "name").is_some()
                                && attribute(source, *node, "id").as_deref() == Some(property))
                    })
                    .collect()
            };
            match matches.as_slice() {
                [] => Ok(None),
                [node] => wrap_element(&named_document, *node).map(Some),
                nodes => {
                    let mut items = Vec::with_capacity(nodes.len());
                    for node in nodes {
                        items.push((wrap_element(&named_document, *node)?, None, None));
                    }
                    Ok(Some(Value::Array(collection(items))))
                }
            }
        }),
        Arc::new(|_, _| Ok(false)),
        Arc::new(|| Ok(Vec::new())),
    );
}

/// Registers the legacy `Image(width, height)` constructor (callable with or
/// without `new`) as a global and on `window`.
///
/// It creates a detached `<img>` element of `document`, setting the `width`
/// and `height` content attributes when those arguments are given. Setting
/// `src` on the result only updates the attribute: image loading is not
/// started, and `load`/`error` events are not fired for such images.
pub(crate) fn register_image_constructor(
    realm: &mut js::Realm,
    document: &Arc<Mutex<Document>>,
) -> JsResult<()> {
    let document = Arc::clone(document);
    let construct: js::HostFunction = Arc::new(move |arguments| {
        let element = document.lock().unwrap().create_element("img")?;
        let node = element.node;
        for (index, attribute) in ["width", "height"].into_iter().enumerate() {
            if let Some(value) = arguments.get(index)
                && !matches!(value, Value::Undefined)
            {
                let number = match value {
                    Value::Number(number) => *number,
                    other => other.to_string().trim().parse().unwrap_or(0.0),
                };
                let number = if number.is_finite() && number > 0.0 {
                    number.trunc() as u32
                } else {
                    0
                };
                document
                    .lock()
                    .unwrap()
                    .set_attribute(node, attribute, &number.to_string())?;
            }
        }
        wrap_element(&document, node)
    });
    let constructor =
        js::Function::from_host_constructor("Image", Arc::clone(&construct), construct);
    // `new Image()` creates an `HTMLImageElement`, so the legacy factory
    // shares that interface's prototype.
    if let Some(Value::Function(image_element)) = realm.registered_global_value("HTMLImageElement")
        && let Some(prototype) = image_element.get_own_property("prototype")
    {
        constructor.set_read_only_property("prototype", prototype);
    }
    realm.register_global_value("Image", Value::Function(constructor.clone()))?;
    if let Some(Value::Object(window)) = realm.registered_global_value("window") {
        window.set("Image", Value::Function(constructor));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn image_constructor_creates_detached_img_elements() {
        let realm = realm_with(PAGE);
        assert_eq!(
            eval(
                &realm,
                "var i = new Image(3, 4); i.src = '/x.png';\
                 i.tagName + ',' + i.width + ',' + i.height + ',' + i.getAttribute('src') + ',' +\
                 document.images.length + ',' + Image().tagName"
            ),
            Value::String("IMG,3,4,/x.png,1,IMG".into())
        );
    }

    use html::parse_raw_html;
    use js::{Realm, Value};

    use crate::document::{Document, register_document};

    fn realm_with(markup: &str) -> Realm {
        let mut realm = Realm::new();
        register_document(
            &mut realm,
            Document::from_html_document(&parse_raw_html(markup)),
        )
        .unwrap();
        realm
    }

    fn eval(realm: &Realm, script: &str) -> Value {
        realm
            .evaluate_script(script)
            .unwrap_or_else(|error| panic!("{script}: {error:?}"))
    }

    const PAGE: &str = "<html><head><title> My  Page </title></head><body>\
        <div id='d'><span class='s'>x</span></div><img name='logo' src='a.png'>\
        <a href='/a' id='l'>a</a><a name='anchor'>b</a><script></script>\
        <form name='f' id='ff'><input name='q'></form></body></html>";

    #[test]
    fn document_exposes_tree_accessors_and_title() {
        let realm = realm_with(PAGE);
        assert_eq!(
            eval(
                &realm,
                "document.documentElement.tagName + ',' + document.head.tagName + ',' +\
                 document.body.tagName + ',' + document.title"
            ),
            Value::String("HTML,HEAD,BODY,My Page".into())
        );
        assert_eq!(
            eval(&realm, "document.title = 'New'; document.title"),
            Value::String("New".into())
        );
    }

    #[test]
    fn document_query_selector_supports_combinators_and_attributes() {
        let realm = realm_with(PAGE);
        assert_eq!(
            eval(
                &realm,
                "document.querySelector('#d > span.s').className + ',' +\
                 document.querySelectorAll('form[name=f] input').length + ',' +\
                 document.querySelector('nav') + ',' +\
                 (document.querySelector('#d span') === document.querySelectorAll('span')[0])"
            ),
            Value::String("s,1,null,true".into())
        );
        assert!(
            realm
                .evaluate_script("document.querySelector('##')")
                .is_err()
        );
    }

    #[test]
    fn document_reports_visible_loading_state_and_collections() {
        let realm = realm_with(PAGE);
        assert_eq!(
            eval(
                &realm,
                "document.hidden + ',' + document.visibilityState + ',' +\
                 document.prerendering + ',' + (document.referrer === '') + ',' +\
                 document.images.length + ',' + document.forms.length + ',' +\
                 document.links.length + ',' + document.scripts.length + ',' +\
                 document.anchors.length + ',' +\
                 (document.images.logo === document.images[0]) + ',' +\
                 (document.forms.namedItem('ff') === document.forms.item(0))"
            ),
            Value::String("false,visible,false,true,1,1,1,1,1,true,true".into())
        );
    }

    #[test]
    fn document_named_access_returns_forms_and_images_by_name() {
        let realm = realm_with(PAGE);
        assert_eq!(
            eval(
                &realm,
                "(document.f === document.forms[0]) + ',' + (document.logo === document.images[0])\
                 + ',' + typeof document.nothing + ',' + typeof document.getElementById"
            ),
            Value::String("true,true,undefined,function".into())
        );
    }

    #[test]
    fn document_cookie_keeps_name_value_pairs_and_deletes_expired_ones() {
        let realm = realm_with(PAGE);
        assert_eq!(
            eval(
                &realm,
                "document.cookie = 'a=1; path=/'; document.cookie = 'b=2';\
                 document.cookie = 'a=3'; var before = document.cookie;\
                 document.cookie = 'b=; expires=Thu, 01 Jan 1970 00:00:00 GMT';\
                 before + '|' + document.cookie"
            ),
            Value::String("b=2; a=3|a=3".into())
        );
    }
}
