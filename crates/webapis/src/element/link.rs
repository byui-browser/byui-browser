//! The HTML anchor element's URL property, and the style sheet members of
//! `<link>` and `<style>`.

use std::sync::{Arc, Mutex};

use html::Namespace;
use js::{Object, Value};
use net::Url;

use crate::document::Document;
use crate::element::Element;

/// Installs the reflected, resolved `HTMLAnchorElement.href` or
/// `HTMLAreaElement.href` property.
pub(super) fn install(object: &Object, element: &Element, document: &Arc<Mutex<Document>>) {
    if element.namespace != Namespace::Html || !matches!(element.local_name.as_str(), "a" | "area")
    {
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
                .map_or_else(|_| String::new(), |url| url.to_string());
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

/// Installs the `HTMLLinkElement` and `HTMLStyleElement` members that
/// describe a style sheet owner: `sheet`, the reflected `media` and `type`,
/// `disabled`, and for `<link>` the reflected `rel`, `as`, `crossOrigin`,
/// `integrity`, `hreflang`, `referrerPolicy`, and resolved `href`.
///
/// `link.disabled` reflects the `disabled` content attribute, which stops the
/// link's sheet from applying; `style.disabled` is the CSSOM `disabled` flag
/// of the element's sheet. Changing any of these restyles the document; see
/// [`crate::style_sheets`].
pub(super) fn install_style_sheet_owner(
    object: &Object,
    element: &Element,
    document: &Arc<Mutex<Document>>,
) {
    if element.namespace != Namespace::Html
        || !matches!(element.local_name.as_str(), "link" | "style")
    {
        return;
    }
    let node = element.node;
    let sheet_document = Arc::clone(document);
    object.define_accessor(
        "sheet",
        Arc::new(move || Ok(crate::style_sheets::element_sheet(&sheet_document, node))),
        None,
    );
    let reflected: &[(&str, &'static str)] = if element.local_name == "link" {
        &[
            ("media", "media"),
            ("type", "type"),
            ("rel", "rel"),
            ("as", "as"),
            ("crossOrigin", "crossorigin"),
            ("integrity", "integrity"),
            ("hreflang", "hreflang"),
            ("referrerPolicy", "referrerpolicy"),
        ]
    } else {
        &[("media", "media"), ("type", "type")]
    };
    for (property, attribute) in reflected {
        reflect(object, property, attribute, node, document);
    }
    if element.local_name == "style" {
        let get_document = Arc::clone(document);
        let set_document = Arc::clone(document);
        object.define_accessor(
            "disabled",
            Arc::new(move || {
                Ok(
                    match crate::style_sheets::element_sheet(&get_document, node) {
                        Value::Object(sheet) => {
                            sheet.get("disabled").unwrap_or(Value::Boolean(false))
                        }
                        _ => Value::Boolean(false),
                    },
                )
            }),
            Some(Arc::new(move |value| {
                if let Value::Object(sheet) =
                    crate::style_sheets::element_sheet(&set_document, node)
                {
                    sheet.set_property("disabled", value)?;
                }
                Ok(())
            })),
        );
        return;
    }
    let disabled_document = Arc::clone(document);
    let set_disabled_document = Arc::clone(document);
    object.define_accessor(
        "disabled",
        Arc::new(move || {
            Ok(Value::Boolean(
                disabled_document
                    .lock()
                    .unwrap()
                    .element_snapshot(node)
                    .is_some_and(|element| element.get_attribute("disabled").is_some()),
            ))
        }),
        Some(Arc::new(move |value| {
            let mut document = set_disabled_document.lock().unwrap();
            if truthy(&value) {
                document.set_attribute(node, "disabled", "").map(|_| ())
            } else {
                document.remove_attribute(node, "disabled").map(|_| ())
            }
        })),
    );
    let getter_document = Arc::clone(document);
    let setter_document = Arc::clone(document);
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
                .and_then(|base| base.join(attribute.trim()))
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

/// Applies ECMAScript `ToBoolean`.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Undefined | Value::Null => false,
        Value::Boolean(value) => *value,
        Value::Number(value) => *value != 0.0 && !value.is_nan(),
        Value::String(value) => !value.is_empty(),
        Value::Function(_) | Value::Object(_) | Value::Array(_) => true,
    }
}

/// Reflects the DOMString content attribute `attribute` as `property`.
fn reflect(
    object: &Object,
    property: &str,
    attribute: &'static str,
    node: html::NodeID,
    document: &Arc<Mutex<Document>>,
) {
    let getter_document = Arc::clone(document);
    let setter_document = Arc::clone(document);
    object.define_accessor(
        property,
        Arc::new(move || {
            Ok(Value::String(
                getter_document
                    .lock()
                    .unwrap()
                    .element_snapshot(node)
                    .and_then(|element| element.get_attribute(attribute).map(str::to_owned))
                    .unwrap_or_default(),
            ))
        }),
        Some(Arc::new(move |value| {
            setter_document
                .lock()
                .unwrap()
                .set_attribute(node, attribute, &value.to_string())
                .map(|_| ())
        })),
    );
}
