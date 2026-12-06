//! `HTMLSelectElement.options` for script element wrappers.
//!
//! The returned object is a same-object, live `HTMLOptionsCollection`-like
//! view. Its `length`, indexed properties, and `item()` method read the
//! select's current descendant option elements, in tree order. The runtime
//! exposes the collection as a host object rather than as a full
//! `HTMLOptionsCollection` interface object; methods that mutate the list are
//! provided by the select implementation.

use std::sync::{Arc, Mutex};

use html::{Namespace, NodeID, NodeKind};
use js::{JsResult, Object, Value};

use crate::document::Document;
use crate::element::{Element, wrap_element};

/// Installs the read-only, live `options` collection on `<select>` wrappers.
pub(super) fn install(object: &Object, element: &Element, document: &Arc<Mutex<Document>>) {
    if element.namespace == Namespace::Html && element.local_name == "select" {
        object.set_read_only(
            "options",
            Value::Object(options_collection(element.node, document)),
        );
    }
}

/// Builds the live collection view for the option descendants of `select`.
fn options_collection(select: NodeID, document: &Arc<Mutex<Document>>) -> Object {
    let collection = Object::new();

    let length_document = document.clone();
    collection.define_accessor(
        "length",
        Arc::new(move || {
            Ok(Value::Number(
                option_nodes(&length_document, select).len() as f64
            ))
        }),
        None,
    );

    let item_document = document.clone();
    collection.set_method(
        "item",
        Arc::new(move |arguments: &[Value]| {
            let index = unsigned_long(arguments.first().unwrap_or(&Value::Undefined));
            option_at(&item_document, select, index)
        }),
    );

    let remove_document = document.clone();
    collection.set_method(
        "remove",
        Arc::new(move |arguments| {
            let Some(value) = arguments.first() else {
                return Ok(Value::Undefined);
            };
            let index = signed_long(value);
            if index >= 0
                && let Some(&node) = option_nodes(&remove_document, select).get(index as usize)
            {
                crate::node::remove_node(&remove_document, node);
            }
            Ok(Value::Undefined)
        }),
    );

    let get_document = document.clone();
    let keys_document = document.clone();
    collection.set_property_hooks(
        Arc::new(move |property| {
            let Some(index) = array_index(property) else {
                return Ok(None);
            };
            let Some(&node) = option_nodes(&get_document, select).get(index) else {
                return Ok(None);
            };
            wrap_element(&get_document, node).map(Some)
        }),
        Arc::new(|property, _value| Ok(array_index(property).is_some())),
        Arc::new(move || {
            Ok((0..option_nodes(&keys_document, select).len())
                .map(|index| index.to_string())
                .collect())
        }),
    );

    collection
}

/// Returns the select's list of options in WHATWG tree order.
pub(super) fn option_nodes(document: &Arc<Mutex<Document>>, select: NodeID) -> Vec<NodeID> {
    let document = document.lock().unwrap();
    let Some(source) = document.html_document() else {
        return Vec::new();
    };
    let mut options = Vec::new();
    collect_options(source, select, &mut options);
    options
}

fn collect_options(source: &html::HTMLDocument, node: NodeID, options: &mut Vec<NodeID>) {
    let Some(entry) = source.get_node(node) else {
        return;
    };
    for &child in entry.get_children() {
        let Some(child_entry) = source.get_node(child) else {
            continue;
        };
        let is_html_element = matches!(child_entry.get_kind(), NodeKind::Element(element) if element.get_namespace() == &Namespace::Html);
        let is_option = matches!(child_entry.get_kind(), NodeKind::Element(element) if element.get_name() == "option");
        if is_html_element && is_option {
            options.push(child);
        }
        if !skip_option_descendants(source, node, child) {
            collect_options(source, child, options);
        }
    }
}

fn skip_option_descendants(source: &html::HTMLDocument, parent: NodeID, node: NodeID) -> bool {
    let Some(node_entry) = source.get_node(node) else {
        return false;
    };
    let NodeKind::Element(element) = node_entry.get_kind() else {
        return false;
    };
    if element.get_namespace() != &Namespace::Html {
        return false;
    }
    match element.get_name().as_str() {
        "select" | "hr" | "option" | "datalist" | "selectedcontent" => true,
        "optgroup" => has_optgroup_ancestor(source, parent),
        _ => false,
    }
}

fn has_optgroup_ancestor(source: &html::HTMLDocument, mut node: NodeID) -> bool {
    while let Some(parent) = source.get_node(node).and_then(|entry| entry.get_parent()) {
        let Some(parent_entry) = source.get_node(parent) else {
            node = parent;
            continue;
        };
        let NodeKind::Element(element) = parent_entry.get_kind() else {
            node = parent;
            continue;
        };
        if element.get_namespace() == &Namespace::Html && element.get_name() == "optgroup" {
            return true;
        }
        node = parent;
    }
    false
}

fn option_at(document: &Arc<Mutex<Document>>, select: NodeID, index: usize) -> JsResult<Value> {
    match option_nodes(document, select).get(index) {
        Some(&node) => wrap_element(document, node),
        None => Ok(Value::Null),
    }
}

fn array_index(property: &str) -> Option<usize> {
    if property.is_empty() || (property.len() > 1 && property.starts_with('0')) {
        return None;
    }
    if !property.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    property.parse().ok()
}

fn unsigned_long(value: &Value) -> usize {
    let number = match value {
        Value::Number(number) => *number,
        Value::Boolean(flag) => f64::from(u8::from(*flag)),
        Value::String(text) => text.trim().parse().unwrap_or(f64::NAN),
        Value::Null => 0.0,
        _ => f64::NAN,
    };
    if !number.is_finite() {
        return 0;
    }
    number.trunc().rem_euclid(4_294_967_296.0) as usize
}

fn signed_long(value: &Value) -> i32 {
    let number = match value {
        Value::Number(number) => *number,
        Value::Boolean(value) => f64::from(u8::from(*value)),
        Value::String(value) => value.trim().parse::<f64>().unwrap_or(f64::NAN),
        Value::Null => 0.0,
        Value::Undefined => f64::NAN,
        _ => value.to_string().trim().parse::<f64>().unwrap_or(f64::NAN),
    };
    if !number.is_finite() || number == 0.0 {
        return 0;
    }
    let modulo = number.trunc().rem_euclid(4_294_967_296.0);
    if modulo >= 2_147_483_648.0 {
        (modulo - 4_294_967_296.0) as i32
    } else {
        modulo as i32
    }
}

#[cfg(test)]
mod tests {
    use html::parse_raw_html;
    use js::{Realm, Value};

    use crate::document::{Document, register_document};

    fn realm_with(markup: &str) -> Realm {
        let mut realm = Realm::new();
        register_document(
            &mut realm,
            Document::from_html_document(&parse_raw_html(markup.to_owned())),
        )
        .unwrap();
        realm
    }

    fn eval(realm: &mut Realm, script: &str) -> Value {
        realm
            .evaluate_script(script)
            .unwrap_or_else(|error| panic!("{script}: {error:?}"))
    }

    #[test]
    fn options_traverse_nested_option_groups_in_tree_order() {
        let mut realm = realm_with(
            "<select id='s'><option id='one'></option><optgroup><option id='two'></option></optgroup><option id='three'></option></select>",
        );
        assert_eq!(
            eval(
                &mut realm,
                "var o = document.getElementById('s').options; o.length + ':' + o[0].getAttribute('id') + ':' + o.item(1).getAttribute('id') + ':' + o[2].getAttribute('id')",
            ),
            Value::String("3:one:two:three".into())
        );
    }

    #[test]
    fn options_is_same_live_object_and_tracks_tree_mutations() {
        let mut realm = realm_with("<select id='s'><option id='one'></option></select>");
        assert_eq!(
            eval(
                &mut realm,
                "var s = document.getElementById('s'); var o = s.options; var n = document.createElement('option'); n.setAttribute('id', 'two'); s.appendChild(n); o === s.options && o.length === 2 && o[1] === n",
            ),
            Value::Boolean(true)
        );
        assert_eq!(eval(&mut realm, "o.item(2)"), Value::Null);
    }
}
