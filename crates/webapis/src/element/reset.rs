//! `HTMLFormElement.reset()` and the supported form-control reset steps.

use std::sync::{Arc, Mutex};

use html::{HTMLDocument, NodeID, NodeKind};
use js::{Object, Value};

use crate::document::Document;
use crate::element::Element;

/// Installs `HTMLFormElement.reset()` on form element wrappers.
///
/// Input value-mode controls restore their current value from the `value`
/// content attribute and clear their dirty-value flag. The other listed
/// controls currently use their content/default state directly in this DOM
/// model, so resetting them requires no additional state transition.
pub(super) fn install(object: &Object, element: &Element, document: &Arc<Mutex<Document>>) {
    if element.local_name != "form" {
        return;
    }

    let form = element.node;
    let document = Arc::clone(document);
    object.set_method(
        "reset",
        Arc::new(move |_| {
            let controls = {
                let document = document.lock().unwrap();
                owned_listed_controls(&document, form)
            };
            let mut document = document.lock().unwrap();
            for control in controls {
                document.reset_input_value(control);
            }
            Ok(Value::Undefined)
        }),
    );
}

/// Returns listed controls owned by `form` in tree order.
fn owned_listed_controls(document: &Document, form: NodeID) -> Vec<NodeID> {
    let Some(source) = document.html_document() else {
        return Vec::new();
    };
    let mut controls = Vec::new();
    collect_controls(source, *source.get_root(), form, &mut controls);
    controls
}

fn collect_controls(source: &HTMLDocument, node: NodeID, form: NodeID, controls: &mut Vec<NodeID>) {
    let Some(entry) = source.get_node(node) else {
        return;
    };
    if let NodeKind::Element(element) = entry.get_kind()
        && matches!(
            element.get_name().as_str(),
            "button" | "fieldset" | "input" | "object" | "output" | "select" | "textarea"
        )
        && form_owner(source, node) == Some(form)
    {
        controls.push(node);
    }
    for child in entry.get_children() {
        collect_controls(source, *child, form, controls);
    }
}

fn form_owner(source: &HTMLDocument, control: NodeID) -> Option<NodeID> {
    let element = source
        .get_node(control)
        .and_then(|node| match node.get_kind() {
            NodeKind::Element(element) => Some(element),
            _ => None,
        })?;
    if let Some(form_id) = element
        .get_attributes()
        .iter()
        .find(|attribute| attribute.get_name() == "form")
        .map(|attribute| attribute.get_value())
    {
        return first_form_with_id(source, form_id);
    }

    let mut current = source.get_node(control).and_then(|node| node.get_parent());
    while let Some(id) = current {
        if matches!(
            source.get_node(id).map(|node| node.get_kind()),
            Some(NodeKind::Element(element)) if element.get_name() == "form"
        ) {
            return Some(id);
        }
        current = source.get_node(id).and_then(|node| node.get_parent());
    }
    None
}

fn first_form_with_id(source: &HTMLDocument, wanted: &str) -> Option<NodeID> {
    if wanted.is_empty() {
        return None;
    }
    let mut stack = vec![*source.get_root()];
    while let Some(id) = stack.pop() {
        let Some(node) = source.get_node(id) else {
            continue;
        };
        if let NodeKind::Element(element) = node.get_kind()
            && element.get_name() == "form"
            && element
                .get_attributes()
                .iter()
                .any(|attribute| attribute.get_name() == "id" && attribute.get_value() == wanted)
        {
            return Some(id);
        }
        stack.extend(node.get_children().iter().rev().copied());
    }
    None
}

#[cfg(test)]
mod tests {
    use html::parse_raw_html;
    use js::{Realm, Value};

    use crate::document::{Document, register_document};

    #[test]
    fn reset_restores_owned_dirty_input_values_and_leaves_other_forms_alone() {
        let mut realm = Realm::new();
        register_document(
            &mut realm,
            Document::from_html_document(&parse_raw_html(
                "<form id='f'><input id='inside' value='initial'></form>\
                 <input id='outside' value='outside'>"
                    .to_owned(),
            )),
        )
        .unwrap();

        assert_eq!(
            realm.evaluate_script(
                "const form = document.getElementById('f');\
                 const inside = document.getElementById('inside');\
                 const outside = document.getElementById('outside');\
                 inside.value = 'changed'; outside.value = 'also changed';\
                 form.reset(); inside.value === 'initial' &&\
                 outside.value === 'also changed' && form.reset() === undefined"
            ),
            Ok(Value::Boolean(true))
        );
    }

    #[test]
    fn reset_uses_the_latest_value_content_attribute_as_the_default() {
        let mut realm = Realm::new();
        register_document(
            &mut realm,
            Document::from_html_document(&parse_raw_html(
                "<form id='f'><input id='input' value='one'></form>".to_owned(),
            )),
        )
        .unwrap();

        assert_eq!(
            realm.evaluate_script(
                "const input = document.getElementById('input');\
                 input.value = 'user value'; input.setAttribute('value', 'two');\
                 document.getElementById('f').reset(); input.value === 'two'"
            ),
            Ok(Value::Boolean(true))
        );
    }
}
