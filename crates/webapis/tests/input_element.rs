//! Regression coverage for the script-visible `HTMLInputElement` wrapper.

use js::{Realm, Value};
use webapis::{Document, register_document};

fn realm(markup: &str) -> Realm {
    let mut realm = Realm::new();
    register_document(
        &mut realm,
        Document::from_html_document(&html::parse_raw_html(markup.to_owned())),
    )
    .unwrap();
    realm
}

#[test]
fn value_is_dirty_and_default_value_reflects_the_content_attribute() {
    let realm = realm("<input id='input' value='from-markup'>");

    assert_eq!(
        realm.evaluate_script(
            "var input = document.getElementById('input');\
             var initial = input.value === 'from-markup' && input.defaultValue === 'from-markup';\
             input.value = 'from-script';\
             input.setAttribute('value', 'from-attribute');\
             var dirty = input.value === 'from-script' && input.defaultValue === 'from-attribute';\
             input.defaultValue = 'new-default';\
             initial && dirty && input.value === 'from-script' && input.defaultValue === 'new-default'",
        ),
        Ok(Value::Boolean(true))
    );
}

#[test]
fn checked_and_boolean_properties_use_boolean_attribute_reflection() {
    let realm = realm("<input id='input' checked disabled>");

    assert_eq!(
        realm.evaluate_script(
            "var input = document.getElementById('input');\
             var initial = input.checked && input.defaultChecked && input.disabled;\
             input.checked = false; input.disabled = false; input.required = true;\
             initial && !input.checked && !input.defaultChecked && !input.disabled &&\
               input.required && !input.hasAttribute('checked') && !input.hasAttribute('disabled')",
        ),
        Ok(Value::Boolean(true))
    );
}

#[test]
fn select_focuses_text_inputs_and_selects_their_utf16_value() {
    let realm = realm("<input id='text' value='A😀z'><input id='number' type='number' value='12'>");

    assert_eq!(
        realm.evaluate_script(
            "var text = document.getElementById('text');\
             var number = document.getElementById('number');\
             var log = '';\
             text.addEventListener('focus', () => { log = log + 'focus;'; });\
             text.select();\
             var selected = text.selectionStart === 0 && text.selectionEnd === 4;\
             number.select();\
             selected && log === 'focus;' && number.selectionStart === null && number.selectionEnd === null",
        ),
        Ok(Value::Boolean(true))
    );
}

#[test]
fn files_is_null_unless_input_is_file_and_file_list_is_empty() {
    let realm = realm("<input id='text'><input id='file' type='file'>");

    assert_eq!(
        realm.evaluate_script(
            "var text = document.getElementById('text');\
             var file = document.getElementById('file');\
             text.files === null && file.files !== null && file.files.length === 0 && file.files.item(0) === null",
        ),
        Ok(Value::Boolean(true))
    );
}
