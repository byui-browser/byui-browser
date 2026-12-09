//! Script-visible `HTMLTextAreaElement.value` and `defaultValue`.
//!
//! The API value is the element's child text until a script or the user
//! sets it; from then on it is kept separately from the DOM (the control is
//! dirty), as in the HTML Standard. Line breaks are normalized to LF.
//! `defaultValue` reads and replaces the child text.
//!
//! The selection API (`selectionStart`, `selectionEnd`,
//! `selectionDirection`, `setSelectionRange()`, and `select()`) reads and
//! moves the same selection user editing uses, in UTF-16 offsets. Limitation:
//! `select` and `selectionchange` events are not fired, and
//! `setRangeText()` is not implemented.

use std::sync::{Arc, Mutex};

use html::Namespace;
use js::{Object, Value};

use html::NodeID;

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
    install_selection(object, node, document);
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

/// Converts a selection offset argument as WebIDL `unsigned long` does for
/// in-range values; negative and non-numeric values read as 0.
fn offset(value: Option<&Value>) -> usize {
    let number = match value {
        Some(Value::Number(number)) => *number,
        Some(Value::String(text)) => text.trim().parse().unwrap_or(0.0),
        Some(Value::Boolean(value)) => f64::from(u8::from(*value)),
        _ => 0.0,
    };
    if number.is_finite() && number > 0.0 {
        number.trunc() as usize
    } else {
        0
    }
}

/// Installs the textarea selection API described in the module docs.
fn install_selection(object: &Object, node: NodeID, document: &Arc<Mutex<Document>>) {
    for (property, start) in [("selectionStart", true), ("selectionEnd", false)] {
        let getter_document = Arc::clone(document);
        let setter_document = Arc::clone(document);
        object.define_accessor(
            property,
            Arc::new(move || {
                let selection = getter_document
                    .lock()
                    .unwrap()
                    .text_control_selection16(node);
                Ok(
                    selection.map_or(Value::Number(0.0), |(selection_start, end, _)| {
                        Value::Number(if start { selection_start } else { end } as f64)
                    }),
                )
            }),
            Some(Arc::new(move |value| {
                let mut document = setter_document.lock().unwrap();
                let Some((current_start, current_end, backward)) =
                    document.text_control_selection16(node)
                else {
                    return Ok(());
                };
                let offset = offset(Some(&value));
                let (new_start, new_end) = if start {
                    (offset, current_end.max(offset))
                } else {
                    (current_start, offset)
                };
                document.set_text_control_selection_range16(node, new_start, new_end, backward);
                Ok(())
            })),
        );
    }
    let direction_document = Arc::clone(document);
    object.define_accessor(
        "selectionDirection",
        Arc::new(move || {
            let backward = direction_document
                .lock()
                .unwrap()
                .text_control_selection16(node)
                .is_some_and(|(_, _, backward)| backward);
            Ok(Value::String(
                if backward { "backward" } else { "forward" }.into(),
            ))
        }),
        None,
    );
    let range_document = Arc::clone(document);
    object.set_method(
        "setSelectionRange",
        Arc::new(move |arguments| {
            let backward = arguments
                .get(2)
                .is_some_and(|direction| direction.to_string() == "backward");
            range_document
                .lock()
                .unwrap()
                .set_text_control_selection_range16(
                    node,
                    offset(arguments.first()),
                    offset(arguments.get(1)),
                    backward,
                );
            Ok(Value::Undefined)
        }),
    );
    let select_document = Arc::clone(document);
    object.set_method(
        "select",
        Arc::new(move |_| {
            select_document
                .lock()
                .unwrap()
                .set_text_control_selection_range16(node, 0, usize::MAX, false);
            Ok(Value::Undefined)
        }),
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

    #[test]
    fn textarea_selection_api_reads_and_moves_the_selection() {
        let mut realm = Realm::new();
        register_document(
            &mut realm,
            Document::from_html_document(&parse_raw_html("<textarea id='t'></textarea>")),
        )
        .unwrap();
        assert_eq!(
            realm.evaluate_script(
                "var t = document.getElementById('t'); var r = [t.selectionStart, t.selectionEnd];\
                 t.value = 'weather'; r.push(t.selectionStart, t.selectionEnd);\
                 t.setSelectionRange(2, 4, 'backward');\
                 r.push(t.selectionStart, t.selectionEnd, t.selectionDirection);\
                 t.setSelectionRange(5, 1); r.push(t.selectionStart, t.selectionEnd);\
                 t.selectionStart = 3; r.push(t.selectionStart, t.selectionEnd);\
                 t.selectionEnd = 99; r.push(t.selectionEnd);\
                 t.select(); r.push(t.selectionStart, t.selectionEnd, t.selectionDirection);\
                 r.join()"
            ),
            Ok(Value::String(
                "0,0,7,7,2,4,backward,1,1,3,3,7,0,7,forward".into()
            ))
        );
    }
}
