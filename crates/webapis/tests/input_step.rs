//! Regression coverage for `HTMLInputElement.step`.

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
fn step_reflects_the_content_attribute_as_a_dom_string() {
    let realm = realm("<input id='input' type='number' step='0.25'>");

    assert_eq!(
        realm.evaluate_script(
            "var input = document.getElementById('input');\
             var initial = input.step === '0.25' && input.getAttribute('step') === '0.25';\
             input.step = 2;\
             var number_stringified = input.step === '2' && input.getAttribute('step') === '2';\
             input.setAttribute('step', 'any');\
             var any_keyword = input.step === 'any';\
             input.setAttribute('step', '');\
             initial && number_stringified && any_keyword && input.step === '' &&\
               input.hasAttribute('step')",
        ),
        Ok(Value::Boolean(true))
    );
}

#[test]
fn step_setter_uses_javascript_dom_string_conversion() {
    let realm = realm("<input id='input'>");

    assert_eq!(
        realm.evaluate_script(
            "var input = document.getElementById('input');\
             input.step = null;\
             var null_stringified = input.step === 'null';\
             input.step = undefined;\
             null_stringified && input.step === 'undefined' &&\
               input.getAttribute('step') === 'undefined'",
        ),
        Ok(Value::Boolean(true))
    );
}

#[test]
fn step_controls_numeric_constraint_validation() {
    let realm = realm(
        "<form id='form'><input id='number' type='number' min='0' step='0.5' value='1.25'></form>",
    );

    assert_eq!(
        realm.evaluate_script(
            "var form = document.getElementById('form');\
             var input = document.getElementById('number');\
             var mismatch = !form.checkValidity();\
             input.setAttribute('step', 'any');\
             var any = form.checkValidity();\
             input.setAttribute('step', '0.25');\
             var positive = form.checkValidity();\
             input.setAttribute('step', '0');\
             var zero_falls_back = !form.checkValidity();\
             input.setAttribute('step', '-2');\
             var negative_falls_back = !form.checkValidity();\
             input.setAttribute('step', 'not-a-number');\
             mismatch && any && positive && zero_falls_back && negative_falls_back",
        ),
        Ok(Value::Boolean(true))
    );
}

#[test]
fn step_uses_minimum_as_the_numeric_step_base() {
    let realm =
        realm("<form id='form'><input type='number' min='0.25' step='0.5' value='0.75'></form>");

    assert_eq!(
        realm.evaluate_script("document.getElementById('form').checkValidity()"),
        Ok(Value::Boolean(true))
    );
}
