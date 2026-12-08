//! `HTMLFormElement.elements` on script-visible form wrappers.
//!
//! The collection is live: every read of `length`, an index, `item()`, or
//! `namedItem()` derives its result from the current document tree. It is a
//! plain host object rather than an `HTMLFormControlsCollection` interface
//! object, matching the collection limitations of this repository.

use std::sync::{Arc, Mutex};

use html::{HTMLDocument, NodeID, NodeKind};
use js::{JsResult, Object, Value};

use crate::document::Document;
use crate::element::get_elements_by_tag_name::ItemNames;
use crate::element::{Element, wrap_element};

/// Installs the `HTMLFormElement.elements` getter on a form wrapper.
///
/// The returned collection contains listed form-associated elements whose form
/// owner is this form, in document tree order. Its indexed properties and
/// methods are live and reflect later DOM mutations.
pub(super) fn install(object: &Object, element: &Element, document: &Arc<Mutex<Document>>) {
    if is_listed_element(&element.local_name) {
        install_form_owner(object, element.node, document);
    }
    if element.local_name != "form" {
        return;
    }

    let form = element.node;
    object.set_read_only(
        "elements",
        Value::Object(elements_collection(form, document)),
    );
    install_form_named_access(object, form, document);
}

/// Installs the read-only `form` attribute of listed form controls: the
/// control's form owner, or `null`.
fn install_form_owner(object: &Object, control: NodeID, document: &Arc<Mutex<Document>>) {
    let document = Arc::clone(document);
    object.define_accessor(
        "form",
        Arc::new(move || {
            let owner = {
                let locked = document.lock().unwrap();
                locked
                    .html_document()
                    .and_then(|source| form_owner(source, control))
            };
            match owner {
                Some(form) => wrap_element(&document, form),
                None => Ok(Value::Null),
            }
        }),
        None,
    );
}

/// Exposes the form's controls as indexed and named properties of the form
/// itself (`form[0]`, `form.q`), like `HTMLFormElement`'s legacy getters.
///
/// Limitation: when several controls share a name, the first one in tree
/// order is returned instead of a `RadioNodeList`, and the form's "past
/// names map" for removed controls is not kept.
fn install_form_named_access(object: &Object, form: NodeID, document: &Arc<Mutex<Document>>) {
    let get_document = Arc::clone(document);
    let keys_document = Arc::clone(document);
    object.set_property_hooks(
        Arc::new(move |property| control_property(&get_document, form, property)),
        Arc::new(|property, _value| Ok(array_index(property).is_some())),
        Arc::new(move || {
            Ok((0..associated_controls(&keys_document, form).len())
                .map(|index| index.to_string())
                .collect())
        }),
    );
}

/// Resolves an indexed or named property of a form or its `elements`.
fn control_property(
    document: &Arc<Mutex<Document>>,
    form: NodeID,
    property: &str,
) -> JsResult<Option<Value>> {
    let node = match array_index(property) {
        Some(index) => associated_controls(document, form)
            .get(index)
            .map(|&(node, _)| node),
        None => named_control(document, form, property),
    };
    match node {
        Some(node) => wrap_element(document, node).map(Some),
        None => Ok(None),
    }
}

/// Builds the live `HTMLFormControlsCollection`-like object for `form`.
fn elements_collection(form: NodeID, document: &Arc<Mutex<Document>>) -> Object {
    let collection = Object::new();

    let length_document = document.clone();
    collection.define_accessor(
        "length",
        Arc::new(move || {
            Ok(Value::Number(
                associated_controls(&length_document, form).len() as f64,
            ))
        }),
        None,
    );

    let item_document = document.clone();
    collection.set_method(
        "item",
        Arc::new(move |arguments| {
            let index = unsigned_long(arguments.first().unwrap_or(&Value::Undefined));
            control_at(&item_document, form, index)
        }),
    );

    let named_document = document.clone();
    collection.set_method(
        "namedItem",
        Arc::new(move |arguments| {
            let name = arguments
                .first()
                .map_or_else(|| "undefined".to_owned(), ToString::to_string);
            let Some(node) = named_control(&named_document, form, &name) else {
                return Ok(Value::Null);
            };
            wrap_element(&named_document, node)
        }),
    );

    let get_document = document.clone();
    let keys_document = document.clone();
    collection.set_property_hooks(
        Arc::new(move |property| control_property(&get_document, form, property)),
        Arc::new(|property, _value| Ok(array_index(property).is_some())),
        Arc::new(move || {
            Ok((0..associated_controls(&keys_document, form).len())
                .map(|index| index.to_string())
                .collect())
        }),
    );

    collection
}

/// Returns the listed elements whose form owner is `form`, in tree order.
fn associated_controls(document: &Arc<Mutex<Document>>, form: NodeID) -> Vec<(NodeID, ItemNames)> {
    let document = document.lock().unwrap();
    let Some(source) = document.html_document() else {
        return Vec::new();
    };
    let mut controls = Vec::new();
    let root = *source.get_root();
    let mut stack: Vec<NodeID> = source
        .get_node(root)
        .map(|node| node.get_children().iter().rev().copied().collect())
        .unwrap_or_default();

    while let Some(id) = stack.pop() {
        let Some(node) = source.get_node(id) else {
            continue;
        };
        if let NodeKind::Element(data) = node.get_kind()
            && is_listed_element(data.get_name())
            && form_owner(source, id) == Some(form)
        {
            controls.push((
                id,
                (attribute(source, id, "id"), attribute(source, id, "name")),
            ));
        }
        stack.extend(node.get_children().iter().rev().copied());
    }

    controls
}

fn control_at(document: &Arc<Mutex<Document>>, form: NodeID, index: usize) -> JsResult<Value> {
    match associated_controls(document, form).get(index) {
        Some(&(node, _)) => wrap_element(document, node),
        None => Ok(Value::Null),
    }
}

fn named_control(document: &Arc<Mutex<Document>>, form: NodeID, name: &str) -> Option<NodeID> {
    if name.is_empty() {
        return None;
    }
    associated_controls(document, form)
        .into_iter()
        .find(|(_, (id, control_name))| {
            id.as_deref() == Some(name) || control_name.as_deref() == Some(name)
        })
        .map(|(node, _)| node)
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
        Value::String(text) => {
            let text = text.trim();
            if text.is_empty() {
                0.0
            } else {
                text.parse().unwrap_or(f64::NAN)
            }
        }
        Value::Null => 0.0,
        _ => f64::NAN,
    };
    if !number.is_finite() || number <= 0.0 {
        0
    } else if number >= usize::MAX as f64 {
        usize::MAX
    } else {
        number.trunc() as usize
    }
}

fn is_listed_element(name: &str) -> bool {
    matches!(
        name,
        "button" | "fieldset" | "input" | "object" | "output" | "select" | "textarea"
    )
}

fn form_owner(source: &HTMLDocument, control: NodeID) -> Option<NodeID> {
    if let Some(form_id) = attribute(source, control, "form") {
        if form_id.is_empty() {
            return None;
        }
        return first_form_with_id(source, &form_id);
    }

    let mut current = source.get_node(control).and_then(|node| node.get_parent());
    while let Some(id) = current {
        if matches!(
            source.get_node(id).map(|node| node.get_kind()),
            Some(NodeKind::Element(data)) if data.get_name() == "form"
        ) {
            return Some(id);
        }
        current = source.get_node(id).and_then(|node| node.get_parent());
    }
    None
}

fn first_form_with_id(source: &HTMLDocument, wanted: &str) -> Option<NodeID> {
    let root = *source.get_root();
    let mut stack: Vec<NodeID> = source
        .get_node(root)
        .map(|node| node.get_children().iter().rev().copied().collect())
        .unwrap_or_default();
    while let Some(id) = stack.pop() {
        let Some(node) = source.get_node(id) else {
            continue;
        };
        if let NodeKind::Element(data) = node.get_kind()
            && data.get_name() == "form"
            && attribute(source, id, "id").as_deref() == Some(wanted)
        {
            return Some(id);
        }
        stack.extend(node.get_children().iter().rev().copied());
    }
    None
}

fn attribute(source: &HTMLDocument, node: NodeID, name: &str) -> Option<String> {
    let NodeKind::Element(data) = source.get_node(node)?.get_kind() else {
        return None;
    };
    data.get_attributes()
        .iter()
        .find(|attribute| attribute.get_name() == name)
        .map(|attribute| attribute.get_value().clone())
}

#[cfg(test)]
mod tests {
    use html::parse_raw_html;
    use js::{Realm, Value};

    use crate::document::{Document, register_document};

    #[test]
    fn elements_contains_owned_listed_controls_in_tree_order() {
        let mut realm = Realm::new();
        register_document(
            &mut realm,
            Document::from_html_document(&parse_raw_html(
                "<form id='f'><input id='first'><div><button id='second'></button></div>\
                 </form><input id='outside' form='f'><input id='other' form='missing'>",
            )),
        )
        .unwrap();

        assert_eq!(
            realm
                .evaluate_script(
                    "const e = document.getElementById('f').elements;\
                     e.length === 3 &&\
                     e[0] === document.getElementById('first') &&\
                     e.item(1) === document.getElementById('second') &&\
                     e.namedItem('outside') === document.getElementById('outside')"
                )
                .unwrap(),
            Value::Boolean(true)
        );
    }
}
