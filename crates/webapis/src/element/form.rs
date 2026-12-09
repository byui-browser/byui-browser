//! `HTMLFormElement.method` on script element wrappers.
//!
//! The property reflects the form's `method` content attribute as an HTML
//! enumerated attribute. The supported keywords are `get`, `post`, and
//! `dialog`; missing and invalid values use the `get` invalid-value default.
//! The setter reflects the JavaScript value to the content attribute without
//! validating it, so a later read applies the enumerated-attribute rules.

use std::sync::{Arc, Mutex};

use html::NodeID;
use js::{JsResult, Object, Value, WeakObject};

use crate::document::Document;
use crate::element::Element;

use super::invoke_attribute_changed_callback;

/// Installs `HTMLFormElement.method` on the wrapper `object` for `element`.
pub(super) fn install(object: &Object, element: &Element, document: &Arc<Mutex<Document>>) {
    if element.local_name != "form" {
        return;
    }

    let node = element.node;
    let getter_document = Arc::clone(document);
    let setter_document = Arc::clone(document);
    let owner = object.downgrade();
    object.define_accessor(
        "method",
        Arc::new(move || Ok(Value::String(method(&getter_document, node)))),
        Some(Arc::new(move |value| {
            set_method(&setter_document, &owner, node, &value.to_string())
        })),
    );
}

/// Returns the canonical keyword for the form method enumerated attribute.
fn method(document: &Arc<Mutex<Document>>, node: NodeID) -> String {
    let value = document
        .lock()
        .unwrap()
        .element_snapshot(node)
        .and_then(|element| element.get_attribute("method").map(str::to_owned));

    match value.as_deref().map(str::to_ascii_lowercase) {
        Some(value) if matches!(value.as_str(), "post" | "dialog") => value,
        _ => "get".to_owned(),
    }
}

/// Reflects a JavaScript assignment to the `method` content attribute.
fn set_method(
    document: &Arc<Mutex<Document>>,
    owner: &WeakObject,
    node: NodeID,
    value: &str,
) -> JsResult<()> {
    let old_value = document
        .lock()
        .unwrap()
        .element_snapshot(node)
        .and_then(|element| element.get_attribute("method").map(str::to_owned));
    document
        .lock()
        .unwrap()
        .set_attribute(node, "method", value)?;
    let new_value = document
        .lock()
        .unwrap()
        .element_snapshot(node)
        .and_then(|element| element.get_attribute("method").map(str::to_owned));
    if old_value != new_value
        && let Some(owner) = owner.upgrade()
    {
        let evaluator = document.lock().unwrap().event_evaluator.clone();
        invoke_attribute_changed_callback(
            &owner,
            "method",
            old_value,
            new_value,
            evaluator.as_ref(),
        );
    }
    Ok(())
}
