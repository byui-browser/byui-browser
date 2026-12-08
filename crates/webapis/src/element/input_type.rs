//! `HTMLInputElement.type` as an enumerated content attribute.
//!
//! The getter returns the canonical keyword for a recognized input type and
//! `text` for a missing or invalid value. The setter stores the supplied
//! `DOMString` unchanged in the content attribute, as required by the HTML
//! Standard's input type state reflection rules.

use std::sync::{Arc, Mutex};

use html::{Namespace, NodeID};
use js::{Object, Value};

use crate::document::Document;
use crate::element::Element;

const DEFAULT_TYPE: &str = "text";

/// Installs `HTMLInputElement.type` on HTML `input` element wrappers.
pub(super) fn install(object: &Object, element: &Element, document: &Arc<Mutex<Document>>) {
    if element.local_name != "input" || element.namespace != Namespace::Html {
        return;
    }

    let node = element.node;
    let getter_document = Arc::clone(document);
    let setter_document = Arc::clone(document);
    object.define_accessor(
        "type",
        Arc::new(move || Ok(Value::String(input_type(&getter_document, node)))),
        Some(Arc::new(move |value| {
            setter_document
                .lock()
                .unwrap()
                .set_attribute(node, "type", &value.to_string())
                .map(|_| ())
        })),
    );
}

/// Returns the input type state represented by the live `type` attribute.
fn input_type(document: &Arc<Mutex<Document>>, node: NodeID) -> String {
    document
        .lock()
        .unwrap()
        .element_snapshot(node)
        .and_then(|element| element.get_attribute("type").map(str::to_owned))
        .and_then(|value| known_type(&value))
        .unwrap_or_else(|| DEFAULT_TYPE.to_owned())
}

/// Maps a case-insensitive input type keyword to its canonical spelling.
fn known_type(value: &str) -> Option<String> {
    let canonical = match value.to_ascii_lowercase().as_str() {
        "hidden" => "hidden",
        "text" => "text",
        "search" => "search",
        "tel" => "tel",
        "url" => "url",
        "email" => "email",
        "password" => "password",
        "date" => "date",
        "month" => "month",
        "week" => "week",
        "time" => "time",
        "datetime-local" => "datetime-local",
        "number" => "number",
        "range" => "range",
        "color" => "color",
        "checkbox" => "checkbox",
        "radio" => "radio",
        "file" => "file",
        "submit" => "submit",
        "image" => "image",
        "reset" => "reset",
        "button" => "button",
        _ => return None,
    };
    Some(canonical.to_owned())
}
