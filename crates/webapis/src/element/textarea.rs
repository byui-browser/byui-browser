//! Script-visible `HTMLTextAreaElement.value` and `defaultValue`.
//!
//! The API value is the element's child text until a script or the user
//! sets it; from then on it is kept separately from the DOM (the control is
//! dirty), as in the HTML Standard. Line breaks are normalized to LF.
//! `defaultValue` reads and replaces the child text. Selection APIs
//! (`selectionStart`, `setSelectionRange`, ...) are not installed.

use std::sync::{Arc, Mutex};

use html::Namespace;
use js::{Object, Value};

use crate::document::{Document, set_script_textarea_value};
use crate::element::Element;

/// Installs `value` and `defaultValue` on `<textarea>` wrappers.
pub(super) fn install(object: &Object, element: &Element, document: &Arc<Mutex<Document>>) {
    if element.local_name != "textarea" || element.namespace != Namespace::Html {
        return;
    }
    let node = element.node;
    let getter_document = Arc::clone(document);
    let setter_document = Arc::clone(document);
    object.define_accessor(
        "value",
        Arc::new(move || {
            Ok(Value::String(
                getter_document
                    .lock()
                    .unwrap()
                    .textarea_value(node)
                    .unwrap_or_default(),
            ))
        }),
        Some(Arc::new(move |value| {
            set_script_textarea_value(
                &mut setter_document.lock().unwrap(),
                node,
                value.to_string(),
            )
            .map(|_| ())
        })),
    );
    let default_document = Arc::clone(document);
    object.define_accessor(
        "defaultValue",
        Arc::new(move || {
            let document = default_document.lock().unwrap();
            Ok(Value::String(
                document
                    .html_document()
                    .and_then(|source| source.text_content(node))
                    .unwrap_or_default(),
            ))
        }),
        None,
    );
}

#[cfg(test)]
mod tests {
    use html::parse_raw_html;
    use js::{Realm, Value};

    use crate::document::{Document, register_document};

    #[test]
    fn textarea_value_starts_from_child_text_and_becomes_dirty() {
        let mut realm = Realm::new();
        register_document(
            &mut realm,
            Document::from_html_document(&parse_raw_html("<textarea id='t'>one\ntwo</textarea>")),
        )
        .unwrap();
        assert_eq!(
            realm.evaluate_script(
                "var t = document.getElementById('t'); var before = t.value; \
                 t.value = 'changed'; before + '|' + t.value + '|' + t.defaultValue"
            ),
            Ok(Value::String("one\ntwo|changed|one\ntwo".into()))
        );
    }
}
