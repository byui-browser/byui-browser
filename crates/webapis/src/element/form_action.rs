//! The `HTMLFormElement.action` reflected URL attribute.
//!
//! Form submission itself and the rest of `HTMLFormElement` are not yet
//! implemented. The getter and setter here operate on the live DOM attribute.

use std::sync::{Arc, Mutex};

use js::{Object, Value};

use crate::document::Document;
use crate::element::Element;

pub(super) fn install(object: &Object, element: &Element, document: &Arc<Mutex<Document>>) {
    if element.local_name != "form" || element.namespace != html::Namespace::Html {
        return;
    }

    let id = element.node;
    let getter_document = document.clone();
    let setter_document = document.clone();
    object.define_accessor(
        "action",
        Arc::new(move || {
            let attribute = getter_document
                .lock()
                .unwrap()
                .element_snapshot(id)
                .and_then(|element| element.get_attribute("action").map(str::to_owned));
            let document_url = crate::node::document_url(&getter_document);
            let Some(attribute) = attribute.filter(|value| !value.is_empty()) else {
                return Ok(Value::String(document_url));
            };
            // URL parsing uses the document base URL (which can come from
            // <base href>), but failure returns the original attribute value.
            let resolved = net::Url::parse(&crate::node::base_uri(&getter_document))
                .and_then(|base| base.join(&attribute))
                .map_or(attribute, |url| url.to_string());
            Ok(Value::String(resolved))
        }),
        Some(Arc::new(move |value| {
            // USVString conversion stores the supplied string in the content
            // attribute. Resolution happens only when the getter is read.
            setter_document
                .lock()
                .unwrap()
                .set_attribute(id, "action", &value.to_string())
                .map(|_| ())
        })),
    );
}
