//! The `HTMLFormElement.target` reflected string attribute.
//!
//! Form submission and browsing-context selection are outside this binding's
//! current scope. This module exposes the HTML Standard's reflected content
//! attribute so script can read and update the form's submission target.

use std::sync::{Arc, Mutex};

use html::Namespace;
use js::{Object, Value};

use crate::document::Document;
use crate::element::Element;

/// Installs the `target` accessor on HTML form elements.
pub(super) fn install(object: &Object, element: &Element, document: &Arc<Mutex<Document>>) {
    if element.local_name != "form" || element.namespace != Namespace::Html {
        return;
    }

    let node = element.node;
    let getter_document = Arc::clone(document);
    let setter_document = Arc::clone(document);
    object.define_accessor(
        "target",
        Arc::new(move || {
            let value = getter_document
                .lock()
                .unwrap()
                .element_snapshot(node)
                .and_then(|element| element.get_attribute("target").map(str::to_owned))
                .unwrap_or_default();
            Ok(Value::String(value))
        }),
        Some(Arc::new(move |value| {
            setter_document
                .lock()
                .unwrap()
                .set_attribute(node, "target", &value.to_string())
                .map(|_| ())
        })),
    );
}
