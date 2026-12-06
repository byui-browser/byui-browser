//! Script-visible [`HTMLSelectElement`] members.
//!
//! Mutations are delegated to the shared `Node.insertBefore` implementation so
//! that select option insertion follows the same Command Node hierarchy and
//! move semantics as other DOM mutations.

use std::sync::{Arc, Mutex};

use html::{Namespace, NodeID, NodeKind};
use js::{JsError, Object, Value};

use crate::document::Document;
use crate::element::{Element, mutate_tree};
use crate::node_tree::NodeInput;

/// Installs the supported script-visible select members.
pub(super) fn install(object: &Object, element: &Element, document: &Arc<Mutex<Document>>) {
    if element.local_name != "select" || element.namespace != Namespace::Html {
        return;
    }

    let node = element.node;
    let add_document = Arc::clone(document);
    object.set_method(
        "add",
        Arc::new(move |arguments| add(&add_document, node, arguments)),
    );
}

/// Implements `HTMLSelectElement.add(element, before)` for option and optgroup
/// elements. A numeric `before` is an option-list index; null, an omitted
/// argument, and an out-of-range index append.
fn add(
    document: &Arc<Mutex<Document>>,
    select: NodeID,
    arguments: &[Value],
) -> js::JsResult<Value> {
    let element = arguments
        .first()
        .ok_or_else(|| JsError::new("TypeError: HTMLSelectElement.add() expects an element"))?;
    let element = crate::element::node_argument(element).ok_or_else(|| {
        JsError::new("TypeError: HTMLSelectElement.add() expects an HTMLOptionElement or HTMLOptGroupElement")
    })?;
    let before = arguments.get(1);

    let locked = document.lock().unwrap();
    let source = locked
        .html_document()
        .ok_or_else(|| JsError::new("NotFoundError: select is not attached to a document"))?;
    let select_node = source
        .get_node(select)
        .ok_or_else(|| JsError::new("NotFoundError: select is not in the document"))?;
    let candidate = source
        .get_node(element.0)
        .ok_or_else(|| JsError::new("NotFoundError: element is not in the document"))?;
    let valid_element = matches!(
        candidate.get_kind(),
        NodeKind::Element(data)
            if data.get_namespace() == &Namespace::Html
                && matches!(data.get_name().as_str(), "option" | "optgroup")
    );
    if !valid_element {
        return Err(JsError::new(
            "TypeError: expected an option or optgroup element",
        ));
    }
    if !matches!(select_node.get_kind(), NodeKind::Element(data) if data.get_name() == "select") {
        return Err(JsError::new(
            "HierarchyRequestError: receiver is not a select",
        ));
    }
    if contains_node(source, element.0, select) {
        return Err(JsError::new(
            "HierarchyRequestError: invalid option hierarchy",
        ));
    }
    drop(locked);

    let reference = before.and_then(|value| match value {
        Value::Null | Value::Undefined => None,
        Value::Boolean(_) | Value::Number(_) | Value::String(_) => {
            option_at(document, select, webidl_long(value))
        }
        Value::Object(_) | Value::Array(_) => crate::element::node_argument(value)
            .and_then(|(id, _)| option_nodes(document, select).contains(&id).then_some(id)),
        _ => None,
    });
    mutate_tree(document, &[element.1], &[], |document| {
        if let Some(reference) = reference {
            document.before(reference, &[NodeInput::Node(element.0)])?;
        } else {
            document.append(select, &[NodeInput::Node(element.0)])?;
        }
        Ok(())
    })?;
    Ok(Value::Undefined)
}

fn contains_node(source: &html::HTMLDocument, ancestor: NodeID, mut node: NodeID) -> bool {
    loop {
        if node == ancestor {
            return true;
        }
        let Some(parent) = source.get_node(node).and_then(|entry| entry.get_parent()) else {
            return false;
        };
        node = parent;
    }
}

fn option_nodes(document: &Arc<Mutex<Document>>, select: NodeID) -> Vec<NodeID> {
    let document = document.lock().unwrap();
    let Some(source) = document.html_document() else {
        return Vec::new();
    };
    fn collect(source: &html::HTMLDocument, node: NodeID, result: &mut Vec<NodeID>) {
        let Some(entry) = source.get_node(node) else {
            return;
        };
        for child in entry.get_children() {
            let Some(NodeKind::Element(element)) =
                source.get_node(*child).map(|entry| entry.get_kind())
            else {
                continue;
            };
            if element.get_namespace() != &Namespace::Html {
                continue;
            }
            if element.get_name() == "option" {
                result.push(*child);
            } else if element.get_name() == "optgroup" {
                collect(source, *child, result);
            }
        }
    }
    let mut result = Vec::new();
    collect(source, select, &mut result);
    result
}

fn option_at(document: &Arc<Mutex<Document>>, select: NodeID, number: i32) -> Option<NodeID> {
    if number < 0 {
        return None;
    }
    option_nodes(document, select).get(number as usize).copied()
}

fn webidl_long(value: &Value) -> i32 {
    let number = match value {
        Value::Boolean(value) => f64::from(u8::from(*value)),
        Value::Number(value) => *value,
        Value::String(value) => value.trim().parse().unwrap_or(f64::NAN),
        _ => 0.0,
    };
    if !number.is_finite() {
        return 0;
    }
    number.trunc().rem_euclid(4_294_967_296.0) as u32 as i32
}
