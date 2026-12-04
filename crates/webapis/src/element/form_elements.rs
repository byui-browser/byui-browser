//! `HTMLFormElement.elements` on script-visible form wrappers.

use std::sync::{Arc, Mutex};

use html::{HTMLDocument, NodeID, NodeKind};
use js::{Object, Value};

use crate::document::Document;
use crate::element::get_elements_by_tag_name::{ItemNames, collection};
use crate::element::{Element, wrap_element};

/// Installs the `HTMLFormElement.elements` getter on a form wrapper.
///
/// The returned collection contains listed form-associated elements whose form
/// owner is this form, in document tree order. The collection uses the
/// codebase's snapshot `HTMLCollection` representation; callers can query the
/// property again after DOM mutations to obtain updated membership.
pub(super) fn install(object: &Object, element: &Element, document: &Arc<Mutex<Document>>) {
    if element.local_name != "form" {
        return;
    }

    let form = element.node;
    let document = document.clone();
    object.define_accessor(
        "elements",
        Arc::new(move || {
            let ids = {
                let document = document.lock().unwrap();
                document
                    .html_document()
                    .map(|source| associated_controls(source, form))
                    .unwrap_or_default()
            };
            let mut entries = Vec::with_capacity(ids.len());
            for (id, names) in ids {
                entries.push((wrap_element(&document, id)?, names));
            }
            Ok(Value::Array(collection(entries)))
        }),
        None,
    );
}

/// Returns the listed elements whose form owner is `form`, in tree order.
fn associated_controls(source: &HTMLDocument, form: NodeID) -> Vec<(NodeID, ItemNames)> {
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
        if let NodeKind::Element(data) = node.get_kind() {
            if is_listed_element(data.get_name()) && form_owner(source, id) == Some(form) {
                controls.push((
                    id,
                    (attribute(source, id, "id"), attribute(source, id, "name")),
                ));
            }
        }
        stack.extend(node.get_children().iter().rev().copied());
    }

    controls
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
                 </form><input id='outside' form='f'><input id='other' form='missing'>"
                    .to_owned(),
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
