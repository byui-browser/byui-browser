//! Script-visible `HTMLInputElement` state and reflected properties.
//!
//! The wrapper keeps the input's live value separate from its `value` content
//! attribute after the `value` setter makes the control dirty. Content
//! attribute writes continue to use [`Document::set_attribute`] and
//! [`Document::remove_attribute`], so the DOM arena remains the single
//! mutation boundary.

use std::sync::{Arc, Mutex};

use html::Namespace;
use js::{Object, Value};

use super::focus::focus_node;
use crate::document::Document;
use crate::element::Element;
use crate::element::focus::blur_element;

/// Installs the script-visible `HTMLInputElement` members on an input wrapper.
pub(super) fn install(object: &Object, element: &Element, document: &Arc<Mutex<Document>>) {
    if element.local_name != "input" || element.namespace != Namespace::Html {
        return;
    }

    let node = element.node;

    let value_document = Arc::clone(document);
    let value_set_document = Arc::clone(document);
    object.define_accessor(
        "value",
        Arc::new(move || {
            Ok(Value::String(
                value_document
                    .lock()
                    .unwrap()
                    .input_value(node)
                    .unwrap_or_default(),
            ))
        }),
        Some(Arc::new(move |value| {
            value_set_document
                .lock()
                .unwrap()
                .set_input_value(node, value.to_string())
        })),
    );

    reflected_string(object, "defaultValue", node, document, "value");
    selection_offset(object, "selectionStart", node, document, true);
    selection_offset(object, "selectionEnd", node, document, false);
    install_files(object, node, document);
    reflected_boolean(object, "checked", node, document, "checked");
    reflected_boolean(object, "defaultChecked", node, document, "checked");
    // The HTML Standard defines this as a reflected DOMString. Type-specific
    // applicability and presentation (including stripping line breaks) are
    // outside webapis until input controls are rendered by the UI pipeline.
    reflected_string(object, "placeholder", node, document, "placeholder");

    let select_document = Arc::clone(document);
    object.set_method(
        "select",
        Arc::new(move |_| {
            let text_entry = {
                let document = select_document.lock().unwrap();
                document
                    .element_snapshot(node)
                    .and_then(|element| element.get_attribute("type").map(str::to_owned))
                    .is_none_or(|input_type| is_text_entry_type(&input_type))
            };
            if !text_entry {
                return Ok(Value::Undefined);
            }
            let rendered = {
                let document = select_document.lock().unwrap();
                document.is_connected(node)
                    && document.computed_styles().value_for(node, "display") != Some("none")
            };
            if rendered {
                let _ = focus_node(&select_document, node)?;
                select_document.lock().unwrap().select_input(node);
            }
            Ok(Value::Undefined)
        }),
    );

    let blur_document = Arc::clone(document);
    object.set_method(
        "blur",
        Arc::new(move |_| {
            blur_element(&blur_document, node)?;
            Ok(Value::Undefined)
        }),
    );

    let validity_document = Arc::clone(document);
    object.set_method(
        "checkValidity",
        Arc::new(move |_| super::check_validity::validate_input(&validity_document, node)),
    );

    let custom_validity_document = Arc::clone(document);
    object.set_method(
        "setCustomValidity",
        Arc::new(move |arguments| {
            let message = arguments
                .first()
                .ok_or_else(|| {
                    js::JsError::new("HTMLInputElement.setCustomValidity() expects one argument")
                })?
                .to_string();
            custom_validity_document
                .lock()
                .unwrap()
                .set_input_custom_validity(node, message);
            Ok(Value::Undefined)
        }),
    );

    for name in [
        "accept",
        "alt",
        "autocomplete",
        "max",
        "min",
        "name",
        "pattern",
        "size",
        "src",
        "step",
    ] {
        reflected_string(object, name, node, document, name);
    }
    for name in ["disabled", "multiple", "readOnly", "required"] {
        let attribute = if name == "readOnly" { "readonly" } else { name };
        reflected_boolean(object, name, node, document, attribute);
    }
}

/// Installs a read-only input selection offset in UTF-16 code units.
fn selection_offset(
    object: &Object,
    property: &str,
    node: html::NodeID,
    document: &Arc<Mutex<Document>>,
    start: bool,
) {
    let document = Arc::clone(document);
    object.define_accessor(
        property,
        Arc::new(move || {
            let mut document = document.lock().unwrap();
            let Some((selection_start, selection_end)) = document.input_selection(node) else {
                return Ok(Value::Null);
            };
            Ok(Value::Number(if start {
                selection_start as f64
            } else {
                selection_end as f64
            }))
        }),
        None,
    );
}

/// Installs the read-only `HTMLInputElement.files` getter.
///
/// The DOM exposes `null` for non-file inputs. This engine has no host file
/// picker or file-list source yet, so file inputs expose an empty, read-only
/// `FileList` object until file selection is wired to the browser UI.
fn install_files(object: &Object, node: html::NodeID, document: &Arc<Mutex<Document>>) {
    let getter_document = Arc::clone(document);
    object.define_accessor(
        "files",
        Arc::new(move || {
            let is_file = getter_document
                .lock()
                .unwrap()
                .element_snapshot(node)
                .and_then(|element| element.get_attribute("type").map(str::to_owned))
                .is_some_and(|input_type| input_type.eq_ignore_ascii_case("file"));
            if !is_file {
                return Ok(Value::Null);
            }

            let files = Object::new();
            files.set_read_only("length", Value::Number(0.0));
            files.set_method("item", Arc::new(|_| Ok(Value::Null)));
            Ok(Value::Object(files))
        }),
        None,
    );
}

fn is_text_entry_type(input_type: &str) -> bool {
    !matches!(
        input_type.to_ascii_lowercase().as_str(),
        "hidden"
            | "button"
            | "checkbox"
            | "color"
            | "date"
            | "datetime-local"
            | "file"
            | "image"
            | "month"
            | "number"
            | "radio"
            | "range"
            | "reset"
            | "submit"
            | "time"
            | "week"
    )
}

/// Installs a DOMString content-attribute reflection on an input wrapper.
fn reflected_string(
    object: &Object,
    property: &str,
    node: html::NodeID,
    document: &Arc<Mutex<Document>>,
    attribute: &str,
) {
    let getter_document = Arc::clone(document);
    let setter_document = Arc::clone(document);
    let attribute = attribute.to_owned();
    let setter_attribute = attribute.clone();
    object.define_accessor(
        property,
        Arc::new(move || {
            Ok(Value::String(
                getter_document
                    .lock()
                    .unwrap()
                    .element_snapshot(node)
                    .and_then(|element| element.get_attribute(&attribute).map(str::to_owned))
                    .unwrap_or_default(),
            ))
        }),
        Some(Arc::new(move |value| {
            setter_document
                .lock()
                .unwrap()
                .set_attribute(node, &setter_attribute, &value.to_string())
                .map(|_| ())
        })),
    );
}

/// Installs a boolean content-attribute reflection on an input wrapper.
///
/// The setter applies JavaScript `ToBoolean`, then mutates the presence-only
/// content attribute through the document's Command Node path.
fn reflected_boolean(
    object: &Object,
    property: &str,
    node: html::NodeID,
    document: &Arc<Mutex<Document>>,
    attribute: &str,
) {
    let getter_document = Arc::clone(document);
    let setter_document = Arc::clone(document);
    let attribute = attribute.to_owned();
    let setter_attribute = attribute.clone();
    object.define_accessor(
        property,
        Arc::new(move || {
            Ok(Value::Boolean(
                getter_document
                    .lock()
                    .unwrap()
                    .element_snapshot(node)
                    .is_some_and(|element| element.get_attribute(&attribute).is_some()),
            ))
        }),
        Some(Arc::new(move |value| {
            let mut document = setter_document.lock().unwrap();
            if javascript_truthy(&value) {
                document
                    .set_attribute(node, &setter_attribute, "")
                    .map(|_| ())
            } else {
                document
                    .remove_attribute(node, &setter_attribute)
                    .map(|_| ())
            }
        })),
    );
}

/// Applies ECMAScript `ToBoolean` to a JavaScript value.
fn javascript_truthy(value: &Value) -> bool {
    match value {
        Value::Undefined | Value::Null => false,
        Value::Boolean(value) => *value,
        Value::Number(value) => *value != 0.0 && !value.is_nan(),
        Value::String(value) => !value.is_empty(),
        Value::Function(_) | Value::Object(_) | Value::Array(_) => true,
    }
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

    fn eval(realm: &mut Realm, script: &str) -> Value {
        realm
            .evaluate_script(script)
            .unwrap_or_else(|error| panic!("{script}: {error:?}"))
    }

    #[test]
    fn blur_clears_input_focus_and_dispatches_non_bubbling_event() {
        let mut realm =
            realm_with("<div id='parent'><input id='field'><button id='next'></button></div>");
        assert_eq!(
            eval(
                &mut realm,
                "var log = ''; \
                 var parent = document.getElementById('parent'); \
                 var field = document.getElementById('field'); \
                 var next = document.getElementById('next'); \
                 parent.addEventListener('blur', () => { log = log + 'parent;'; }); \
                 field.addEventListener('blur', () => { log = log + 'field;'; }); \
                 field.focus(); field.blur(); field.blur(); next.focus(); log"
            ),
            Value::String("field;".to_owned())
        );
    }

    #[test]
    fn blur_on_an_unfocused_input_is_a_no_op() {
        let mut realm = realm_with("<input id='field'><button id='next'></button>");
        assert_eq!(
            eval(
                &mut realm,
                "var count = 0; \
                 var field = document.getElementById('field'); \
                 field.addEventListener('blur', () => { count = count + 1; }); \
                 field.blur(); count"
            ),
            Value::Number(0.0)
        );
    }
}
