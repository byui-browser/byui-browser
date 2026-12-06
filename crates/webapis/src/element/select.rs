//! Script-visible [`HTMLSelectElement`] members.
//!
//! Mutations are delegated to the shared `Node.insertBefore` implementation so
//! that select option insertion follows the same Command Node hierarchy and
//! move semantics as other DOM mutations.

use std::sync::{Arc, Mutex};

use html::{Namespace, NodeID, NodeKind};
use js::{JsError, Object, Value};

use crate::document::Document;
use crate::element::Element;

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
/// argument, and an out-of-range index append. An element `before` is inserted
/// before directly when it is a child of this select; other references append,
/// matching the HTML options collection algorithm's effective end position.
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
            "HierarchyRequestError: only option and optgroup elements may be added",
        ));
    }
    if !matches!(select_node.get_kind(), NodeKind::Element(data) if data.get_name() == "select") {
        return Err(JsError::new(
            "HierarchyRequestError: receiver is not a select",
        ));
    }
    drop(source);
    drop(locked);

    let reference = before.and_then(|value| match value {
        Value::Null | Value::Undefined => None,
        Value::Number(number) => option_at(document, select, *number),
        Value::Object(_) | Value::Array(_) => crate::element::node_argument(value)
            .and_then(|(id, _)| is_direct_child(document, select, id).then_some(id)),
        _ => None,
    });
    let mut args = vec![Value::Object(element.1)];
    args.push(reference.map_or(Value::Null, |id| {
        crate::node::wrap(document, id).unwrap_or(Value::Null)
    }));
    crate::node::call("insertBefore", &args)
}

fn is_direct_child(document: &Arc<Mutex<Document>>, parent: NodeID, child: NodeID) -> bool {
    document
        .lock()
        .unwrap()
        .html_document()
        .and_then(|source| source.get_node(child))
        .and_then(|node| node.get_parent())
        == Some(parent)
}

fn option_at(document: &Arc<Mutex<Document>>, select: NodeID, number: f64) -> Option<NodeID> {
    if !number.is_finite() || number < 0.0 {
        return None;
    }
    let index = number.trunc() as usize;
    let document = document.lock().unwrap();
    let source = document.html_document()?;
    let children = source.get_node(select)?.get_children();
    children
        .iter()
        .filter(|id| {
            source.get_node(**id).is_some_and(|node| {
                matches!(node.get_kind(), NodeKind::Element(data) if data.get_namespace() == &Namespace::Html && matches!(data.get_name().as_str(), "option" | "optgroup"))
            })
        })
        .nth(index)
        .copied()
}
