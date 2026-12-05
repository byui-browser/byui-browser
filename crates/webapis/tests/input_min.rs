//! Regression coverage for `HTMLInputElement.min`.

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
fn min_reflects_the_content_attribute_and_stringifies_assignments() {
    let realm = realm("<input id='input' min='2'>");

    assert_eq!(
        realm.evaluate_script(
            "var input = document.getElementById('input'); \
             input.min === '2' && input.getAttribute('min') === '2' && \
             (input.min = 4) === 4 && input.min === '4' && \
             input.getAttribute('min') === '4' && \
             input.setAttribute('min', '6') === undefined && input.min === '6'",
        ),
        Ok(Value::Boolean(true))
    );
}

#[test]
fn min_contributes_to_number_input_constraint_validation() {
    let realm = realm("<form id='form'><input id='input' type='number' min='10' value='9'></form>");

    assert_eq!(
        realm.evaluate_script(
            "var form = document.getElementById('form'); \
             var input = document.getElementById('input'); \
             !form.checkValidity() && (input.min = 8) === 8 && form.checkValidity()",
        ),
        Ok(Value::Boolean(true))
    );
}

#[test]
fn min_is_ignored_for_text_inputs_and_malformed_numeric_values() {
    let realm = realm(
        "<form id='form'>\
            <input id='text' min='10' value='9'>\
            <input id='number' type='number' min='not-a-number' value='9'>\
        </form>",
    );

    assert_eq!(
        realm.evaluate_script(
            "var form = document.getElementById('form'); \
             form.checkValidity() && \
             (document.getElementById('number').min = 'Infinity') === 'Infinity' && \
             form.checkValidity()",
        ),
        Ok(Value::Boolean(true))
    );
}
