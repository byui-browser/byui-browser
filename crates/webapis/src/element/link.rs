//! The HTML anchor element's URL property.

use std::sync::{Arc, Mutex};

use html::Namespace;
use js::{Object, Value};
use net::Url;

use crate::document::Document;
use crate::element::Element;

/// Installs the reflected, resolved `HTMLAnchorElement.href` property.
pub(super) fn install(object: &Object, element: &Element, document: &Arc<Mutex<Document>>) {
    if element.namespace != Namespace::Html || element.local_name != "a" {
        return;
    }

    let node = element.node;
    let getter_document = document.clone();
    let setter_document = document.clone();
    object.define_accessor(
        "href",
        Arc::new(move || {
            let attribute = getter_document
                .lock()
                .unwrap()
                .element_snapshot(node)
                .and_then(|element| element.get_attribute("href").map(str::to_owned));
            let Some(attribute) = attribute else {
                return Ok(Value::String(String::new()));
            };
            let base = crate::node::base_uri(&getter_document);
            let resolved = Url::parse(&base)
                .and_then(|base| base.join(&attribute))
                .map_or(attribute, |url| url.to_string());
            Ok(Value::String(resolved))
        }),
        Some(Arc::new(move |value| {
            setter_document
                .lock()
                .unwrap()
                .set_attribute(node, "href", &value.to_string())
                .map(|_| ())
        })),
    );
}
