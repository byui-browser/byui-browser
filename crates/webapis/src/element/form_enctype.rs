//! `HTMLFormElement.enctype` on script-visible form wrappers.
//!
//! The property reflects the `enctype` content attribute as an enumerated
//! attribute. Its missing and invalid value defaults are both
//! `application/x-www-form-urlencoded`; recognized keywords are returned in
//! their canonical lowercase spelling.

use std::sync::{Arc, Mutex};

use html::NodeID;
use js::{JsResult, Object, Value, WeakObject};

use crate::document::Document;
use crate::element::{Element, invoke_attribute_changed_callback};

const DEFAULT_ENCTYPE: &str = "application/x-www-form-urlencoded";

/// Installs `HTMLFormElement.enctype` on a `form` element wrapper.
pub(super) fn install(object: &Object, element: &Element, document: &Arc<Mutex<Document>>) {
    if element.local_name != "form" {
        return;
    }

    let node = element.node;
    let getter_document = Arc::clone(document);
    let setter_document = Arc::clone(document);
    let owner = object.downgrade();
    object.define_accessor(
        "enctype",
        Arc::new(move || Ok(Value::String(enctype(&getter_document, node)))),
        Some(Arc::new(move |value| {
            set_enctype(&setter_document, &owner, node, &value.to_string())
        })),
    );
}

/// Returns the canonical state of the form's enumerated `enctype` attribute.
fn enctype(document: &Arc<Mutex<Document>>, node: NodeID) -> String {
    document
        .lock()
        .unwrap()
        .element_snapshot(node)
        .and_then(|element| element.get_attribute("enctype").map(str::to_owned))
        .and_then(|value| known_enctype(&value))
        .unwrap_or_else(|| DEFAULT_ENCTYPE.to_owned())
}

fn known_enctype(value: &str) -> Option<String> {
    match value.to_ascii_lowercase().as_str() {
        "application/x-www-form-urlencoded" => Some(DEFAULT_ENCTYPE.to_owned()),
        "multipart/form-data" => Some("multipart/form-data".to_owned()),
        "text/plain" => Some("text/plain".to_owned()),
        _ => None,
    }
}

/// Sets the content attribute and runs the wrapper's custom-element reaction.
fn set_enctype(
    document: &Arc<Mutex<Document>>,
    owner: &WeakObject,
    node: NodeID,
    value: &str,
) -> JsResult<()> {
    let old_value = document
        .lock()
        .unwrap()
        .element_snapshot(node)
        .and_then(|element| element.get_attribute("enctype").map(str::to_owned));
    document
        .lock()
        .unwrap()
        .set_attribute(node, "enctype", value)?;
    let new_value = document
        .lock()
        .unwrap()
        .element_snapshot(node)
        .and_then(|element| element.get_attribute("enctype").map(str::to_owned));
    if old_value != new_value
        && let Some(owner) = owner.upgrade()
    {
        let evaluator = document.lock().unwrap().event_evaluator.clone();
        invoke_attribute_changed_callback(
            &owner,
            "enctype",
            old_value,
            new_value,
            evaluator.as_ref(),
        );
    }
    Ok(())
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
    fn enctype_reflects_known_values_and_defaults_invalid_values() {
        let realm = realm_with(
            "<form id='missing'></form><form id='known' enctype='MULTIPART/FORM-DATA'></form>\
             <form id='invalid' enctype='application/json'></form>",
        );
        assert_eq!(
            realm.evaluate_script(
                "var missing = document.getElementById('missing').enctype; \
                 var known = document.getElementById('known').enctype; \
                 var invalid = document.getElementById('invalid').enctype; \
                 missing + '|' + known + '|' + invalid",
            ),
            Ok(Value::String(
                "application/x-www-form-urlencoded|multipart/form-data|application/x-www-form-urlencoded"
                    .into(),
            ))
        );
    }

    #[test]
    fn enctype_setter_reflects_raw_value_and_getter_uses_enumerated_state() {
        let realm = realm_with("<form id='form'></form>");
        assert_eq!(
            realm.evaluate_script(
                "var form = document.getElementById('form'); form.enctype = 'text/plain'; \
                 var known = form.enctype === 'text/plain' && form.getAttribute('enctype') === 'text/plain'; \
                 form.enctype = 'invalid'; \
                 known && form.enctype === 'application/x-www-form-urlencoded' && form.getAttribute('enctype') === 'invalid'",
            ),
            Ok(Value::Boolean(true))
        );
    }
}
