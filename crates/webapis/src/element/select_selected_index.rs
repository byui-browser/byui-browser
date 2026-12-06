//! `HTMLSelectElement.selectedIndex` over the shared HTML arena.

use std::sync::{Arc, Mutex};

use html::{Namespace, NodeID, NodeKind};
use js::{Object, Value};

use crate::document::Document;
use crate::element::Element;

/// Installs the live `HTMLSelectElement.selectedIndex` getter and setter.
pub(super) fn install(object: &Object, element: &Element, document: &Arc<Mutex<Document>>) {
    if element.local_name != "select" || element.namespace != Namespace::Html {
        return;
    }

    let node = element.node;
    let getter_document = Arc::clone(document);
    let setter_document = Arc::clone(document);
    object.define_accessor(
        "selectedIndex",
        Arc::new(move || {
            let document = getter_document.lock().unwrap();
            let index = document
                .html_document()
                .map(|source| selected_index(source, node))
                .unwrap_or(-1);
            Ok(Value::Number(index as f64))
        }),
        Some(Arc::new(move |value| {
            let index = value.to_string().parse::<f64>().unwrap_or(0.0);
            let index = if index.is_finite() {
                index.trunc() as isize
            } else {
                isize::MIN
            };
            let mut document = setter_document.lock().unwrap();
            let options = document
                .html_document()
                .map(|source| option_nodes(source, node))
                .unwrap_or_default();

            // The setter first clears selectedness on every option, then
            // selects the option at the requested index when it exists.
            for option in &options {
                document.remove_attribute(*option, "selected")?;
            }
            if index >= 0 && (index as usize) < options.len() {
                document.set_attribute(options[index as usize], "selected", "")?;
            }
            Ok(())
        })),
    );
}

/// Returns the first selected option's index, or `-1` when none is selected.
fn selected_index(source: &html::HTMLDocument, select: NodeID) -> isize {
    option_nodes(source, select)
        .iter()
        .position(|option| {
            source
                .get_node(*option)
                .and_then(|node| match node.get_kind() {
                    NodeKind::Element(element) => Some(element),
                    _ => None,
                })
                .is_some_and(|element| {
                    element
                        .get_attributes()
                        .iter()
                        .any(|attribute| attribute.get_name() == "selected")
                })
        })
        .map_or(-1, |index| index as isize)
}

/// Collects option descendants in tree order, including options in optgroups.
fn option_nodes(source: &html::HTMLDocument, select: NodeID) -> Vec<NodeID> {
    fn collect(source: &html::HTMLDocument, node: NodeID, options: &mut Vec<NodeID>) {
        let Some(node_data) = source.get_node(node) else {
            return;
        };
        if let NodeKind::Element(element) = node_data.get_kind() {
            if element.get_name() == "option" {
                options.push(node);
                return;
            }
        }
        for child in node_data.get_children() {
            collect(source, *child, options);
        }
    }

    let mut options = Vec::new();
    if let Some(node) = source.get_node(select) {
        for child in node.get_children() {
            collect(source, *child, &mut options);
        }
    }
    options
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

    #[test]
    fn selected_index_getter_returns_first_selected_option_or_negative_one() {
        let mut realm = realm_with(
            "<select id='s'><option>one</option><optgroup><option selected>two</option></optgroup><option selected>three</option></select>",
        );
        assert_eq!(
            realm
                .evaluate_script("document.getElementById('s').selectedIndex")
                .unwrap(),
            Value::Number(1.0)
        );
        assert_eq!(
            realm
                .evaluate_script("document.getElementById('s').selectedIndex = -1; document.getElementById('s').selectedIndex")
                .unwrap(),
            Value::Number(-1.0)
        );
    }

    #[test]
    fn selected_index_setter_clears_and_selects_the_requested_option() {
        let mut realm = realm_with(
            "<select id='s'><option selected>one</option><option>two</option><option>three</option></select>",
        );
        assert_eq!(
            realm
                .evaluate_script("const s = document.getElementById('s'); s.selectedIndex = 2; [s.selectedIndex, s.children[0].hasAttribute('selected'), s.children[2].hasAttribute('selected')]")
                .unwrap(),
            Value::Array(vec![
                Value::Number(2.0),
                Value::Boolean(false),
                Value::Boolean(true),
            ])
        );
        assert_eq!(
            realm
                .evaluate_script("document.getElementById('s').selectedIndex = 99; document.getElementById('s').selectedIndex")
                .unwrap(),
            Value::Number(-1.0)
        );
    }
}
