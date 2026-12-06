//! Regression coverage for `HTMLInputElement.pattern`.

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
fn pattern_reflects_the_content_attribute_through_the_command_node() {
    let realm = realm("<input id='input' pattern='[A-Z]+'>");

    assert_eq!(
        realm.evaluate_script(
            "var input = document.getElementById('input');\
             var initial = input.pattern === '[A-Z]+' && input.getAttribute('pattern') === '[A-Z]+';\
             input.pattern = 42;\
             var property_write = input.pattern === '42' && input.getAttribute('pattern') === '42';\
             input.setAttribute('pattern', '[0-9]+');\
             var attribute_write = input.pattern === '[0-9]+';\
             input.pattern = '';\
             initial && property_write && attribute_write && input.pattern === '' && input.hasAttribute('pattern') && input.getAttribute('pattern') === ''",
        ),
        Ok(Value::Boolean(true))
    );
}

#[test]
fn pattern_is_exposed_only_on_html_input_elements() {
    let realm = realm("<div id='div'></div><input id='input'>");

    assert_eq!(
        realm.evaluate_script(
            "var div = document.getElementById('div');\
             var input = document.getElementById('input');\
             div.pattern === undefined && input.pattern === ''",
        ),
        Ok(Value::Boolean(true))
    );
}

#[test]
fn pattern_participates_in_constraint_validation_for_applicable_types() {
    let realm = realm(
        "<form id='valid'><input pattern='[A-Z]{2}' value='AB'></form>\
         <form id='invalid'><input pattern='[A-Z]{2}' value='Ab'></form>\
         <form id='number'><input type='number' pattern='[A-Z]+' value='12'></form>",
    );

    assert_eq!(
        realm.evaluate_script(
            "document.getElementById('valid').checkValidity() &&\
             !document.getElementById('invalid').checkValidity() &&\
             document.getElementById('number').checkValidity()",
        ),
        Ok(Value::Boolean(true))
    );
}

#[test]
fn invalid_pattern_is_ignored_and_multiple_emails_match_each_value() {
    let realm = realm(
        "<form id='invalid-pattern'><input pattern='[' value='anything'></form>\
         <form id='multiple-valid'><input type='email' multiple pattern='[^@]+@example\\.com' value='a@example.com,b@example.com'></form>\
         <form id='multiple-invalid'><input type='email' multiple pattern='[^@]+@example\\.com' value='a@example.com,b@other.test'></form>",
    );

    assert_eq!(
        realm.evaluate_script(
            "document.getElementById('invalid-pattern').checkValidity() &&\
             document.getElementById('multiple-valid').checkValidity() &&\
             !document.getElementById('multiple-invalid').checkValidity()",
        ),
        Ok(Value::Boolean(true))
    );
}
