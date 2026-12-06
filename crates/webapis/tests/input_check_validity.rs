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
