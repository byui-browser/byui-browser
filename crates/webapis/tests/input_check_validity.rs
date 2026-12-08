//! Regression coverage for `HTMLInputElement.checkValidity()`.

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
fn check_validity_reuses_constraint_validation_and_dispatches_invalid() {
    let realm = realm("<input id='input' required>");

    assert_eq!(
        realm.evaluate_script(
            "var input = document.getElementById('input');\
             var count = 0;\
             var details = '';\
             input.addEventListener('invalid', function(event) {\
                 count++;\
                 details = event.target === input && !event.bubbles && event.cancelable;\
             });\
             var first = !input.checkValidity();\
             input.value = 'filled';\
             var second = input.checkValidity();\
             first && second && count === 1 && details"
        ),
        Ok(Value::Boolean(true))
    );
}

#[test]
fn check_validity_ignores_barred_and_disabled_inputs() {
    let realm =
        realm("<input id='hidden' type='hidden' required><input id='disabled' disabled required>");

    assert_eq!(
        realm.evaluate_script(
            "document.getElementById('hidden').checkValidity() &&\
             document.getElementById('disabled').checkValidity()"
        ),
        Ok(Value::Boolean(true))
    );
}

#[test]
fn set_custom_validity_controls_input_and_form_validity() {
    let realm = realm("<form id='form'><input id='input'></form>");

    assert_eq!(
        realm.evaluate_script(
            "var input = document.getElementById('input');\
             var form = document.getElementById('form');\
             var result = input.setCustomValidity('Please choose a value');\
             var invalid = !input.checkValidity() && !form.checkValidity();\
             input.setCustomValidity('');\
             result === undefined && invalid && input.checkValidity() && form.checkValidity()"
        ),
        Ok(Value::Boolean(true))
    );
}

#[test]
fn set_custom_validity_uses_dom_string_conversion() {
    let realm = realm("<input id='input'>");

    assert_eq!(
        realm.evaluate_script(
            "var input = document.getElementById('input');\
             input.setCustomValidity(42);\
             var custom = !input.checkValidity();\
             input.setCustomValidity(null);\
             var null_still_invalid = !input.checkValidity();\
             input.setCustomValidity('');\
             custom && null_still_invalid && input.checkValidity()"
        ),
        Ok(Value::Boolean(true))
    );
}
