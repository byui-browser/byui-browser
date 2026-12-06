//! `HTMLSelectElement.selectedIndex` over the shared HTML arena.

use std::sync::{Arc, Mutex};

use html::{Namespace, NodeID, NodeKind};
use js::{Object, Value};

use crate::document::Document;
use crate::element::Element;

/// Installs the live `HTMLSelectElement.selectedIndex` getter and setter.
pub(super) fn install(object: &Object, element: &Element, document: &Arc<Mutex<Document>>) {
    if element.namespace != Namespace::Html {
        return;
    }

    if element.local_name == "option" {
        install_option_selected(object, element.node, document);
        return;
    }
    if element.local_name != "select" {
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
                .map(|source| selected_index(&document, source, node))
                .unwrap_or(-1);
            Ok(Value::Number(index as f64))
        }),
        Some(Arc::new(move |value| {
            let index = webidl_long(&value);
            let mut document = setter_document.lock().unwrap();
            let options = document
                .html_document()
                .map(|source| option_nodes(source, node))
                .unwrap_or_default();

            // Change live selectedness without changing the `selected`
            // content attribute, which represents default selectedness.
            for option in &options {
                document.set_option_selectedness(*option, false, false)?;
            }
            if index >= 0 && (index as usize) < options.len() {
                document.set_option_selectedness(options[index as usize], true, true)?;
            }
            Ok(())
        })),
    );
}

fn install_option_selected(object: &Object, node: NodeID, document: &Arc<Mutex<Document>>) {
    let getter_document = Arc::clone(document);
    let setter_document = Arc::clone(document);
    object.define_accessor(
        "selected",
        Arc::new(move || {
            Ok(Value::Boolean(
                getter_document.lock().unwrap().option_selected(node),
            ))
        }),
        Some(Arc::new(move |value| {
            setter_document.lock().unwrap().set_option_selectedness(
                node,
                javascript_truthy(&value),
                true,
            )?;
            Ok(())
        })),
    );
}

/// Returns the first selected option's index, or `-1` when none is selected.
fn selected_index(document: &Document, source: &html::HTMLDocument, select: NodeID) -> isize {
    option_nodes(source, select)
        .iter()
        .position(|option| document.option_selected(*option))
        .map_or(-1, |index| index as isize)
}

/// Converts a JavaScript value using Web IDL's signed `long` conversion.
fn webidl_long(value: &Value) -> i32 {
    let number = match value {
        Value::Undefined => f64::NAN,
        Value::Null => 0.0,
        Value::Boolean(value) => f64::from(u8::from(*value)),
        Value::Number(value) => *value,
        Value::String(value) => parse_number(value),
        Value::Object(_) | Value::Array(_) | Value::Function(_) => parse_number(&value.to_string()),
    };
    if !number.is_finite() || number == 0.0 {
        return 0;
    }
    let modulo = number.trunc().rem_euclid(4_294_967_296.0) as u32;
    modulo as i32
}

fn parse_number(value: &str) -> f64 {
    let value = value.trim();
    if value.is_empty() {
        0.0
    } else {
        value.parse().unwrap_or(f64::NAN)
    }
}

fn javascript_truthy(value: &Value) -> bool {
    match value {
        Value::Undefined | Value::Null => false,
        Value::Boolean(value) => *value,
        Value::Number(value) => *value != 0.0 && !value.is_nan(),
        Value::String(value) => !value.is_empty(),
        Value::Object(_) | Value::Array(_) | Value::Function(_) => true,
    }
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
        let realm = realm_with(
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
        let realm = realm_with(
            "<select id='s'><option selected>one</option><option>two</option><option>three</option></select>",
        );
        realm
            .evaluate_script("var s = document.getElementById('s'); s.selectedIndex = 2")
            .unwrap();
        realm
            .evaluate_script("var s = document.getElementById('s')")
            .unwrap();
        for (script, expected) in [
            ("s.selectedIndex", Value::Number(2.0)),
            ("s.children[0].selected", Value::Boolean(false)),
            ("s.children[2].selected", Value::Boolean(true)),
            (
                "s.children[0].hasAttribute('selected')",
                Value::Boolean(true),
            ),
            (
                "s.children[2].hasAttribute('selected')",
                Value::Boolean(false),
            ),
        ] {
            assert_eq!(realm.evaluate_script(script).unwrap(), expected);
        }
        assert_eq!(
            realm
                .evaluate_script("document.getElementById('s').selectedIndex = 99; document.getElementById('s').selectedIndex")
                .unwrap(),
            Value::Number(-1.0)
        );
    }

    #[test]
    fn selected_index_initializes_live_state_from_default_selection() {
        let realm =
            realm_with("<select id='s'><option selected>one</option><option>two</option></select>");
        for (script, expected) in [
            (
                "document.getElementById('s').selectedIndex",
                Value::Number(0.0),
            ),
            (
                "document.getElementById('s').children[0].selected",
                Value::Boolean(true),
            ),
            (
                "document.getElementById('s').children[0].hasAttribute('selected')",
                Value::Boolean(true),
            ),
        ] {
            assert_eq!(realm.evaluate_script(script).unwrap(), expected);
        }
    }

    #[test]
    fn selected_index_setter_uses_webidl_long_conversion() {
        let realm = realm_with(
            "<select id='s'><option>one</option><option>two</option><option>three</option></select>",
        );
        assert_eq!(
            realm
                .evaluate_script(
                    "var s = document.getElementById('s'); s.selectedIndex = true; s.selectedIndex"
                )
                .unwrap(),
            Value::Number(1.0)
        );
        assert_eq!(
            realm
                .evaluate_script("var s2 = document.getElementById('s'); s2.selectedIndex = ' 2 '; s2.selectedIndex")
                .unwrap(),
            Value::Number(2.0)
        );
        assert_eq!(
            realm
                .evaluate_script("var s3 = document.getElementById('s'); s3.selectedIndex = Infinity; s3.selectedIndex")
                .unwrap(),
            Value::Number(0.0)
        );
    }
}
