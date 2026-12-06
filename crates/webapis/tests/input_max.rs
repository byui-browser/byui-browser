//! Regression coverage for `HTMLInputElement.max`.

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
fn max_reflects_the_content_attribute_and_stringifies_setter_values() {
    let realm = realm("<input id='input' max='10'>");

    assert_eq!(
        realm.evaluate_script(
            "var input = document.getElementById('input'); \
             var initial = input.max === '10' && input.getAttribute('max') === '10'; \
             input.max = 20; \
             var setter = input.max === '20' && input.getAttribute('max') === '20'; \
             input.setAttribute('max', '30'); \
             initial && setter && input.max === '30';",
        ),
        Ok(Value::Boolean(true))
    );
}

#[test]
fn max_participates_in_number_input_constraint_validation() {
    let realm =
        realm("<form id='form'><input id='input' type='number' value='11' max='10'></form>");

    assert_eq!(
        realm.evaluate_script(
            "var form = document.getElementById('form'); \
             var input = document.getElementById('input'); \
             var too_large = !form.checkValidity(); \
             input.setAttribute('value', '10'); \
             too_large && form.checkValidity();",
        ),
        Ok(Value::Boolean(true))
    );
}
