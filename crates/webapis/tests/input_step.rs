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
