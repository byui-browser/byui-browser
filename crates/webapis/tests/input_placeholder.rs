//! Regression coverage for `HTMLInputElement.placeholder`.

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
fn placeholder_reflects_getter_setter_and_content_attribute_changes() {
    let realm = realm("<input id='input' placeholder='from-markup'>");

    assert_eq!(
        realm.evaluate_script(
            "var input = document.getElementById('input'); \
             var initial = input.placeholder === 'from-markup' && \
               input.getAttribute('placeholder') === 'from-markup'; \
             input.placeholder = 42; \
             var property_write = input.placeholder === '42' && \
               input.getAttribute('placeholder') === '42'; \
             input.setAttribute('placeholder', 'from-attribute'); \
             var attribute_write = input.placeholder === 'from-attribute'; \
             input.setAttribute('placeholder', ''); \
             initial && property_write && attribute_write && input.placeholder === '' && \
               input.getAttribute('placeholder') === ''",
        ),
        Ok(Value::Boolean(true))
    );
}

#[test]
fn placeholder_is_an_empty_dom_string_when_missing_on_any_input_type() {
    let realm = realm("<input id='number' type='number'>");

    assert_eq!(
        realm.evaluate_script(
            "var input = document.getElementById('number'); \
             input.placeholder === '' && input.getAttribute('placeholder') === null",
        ),
        Ok(Value::Boolean(true))
    );
}

#[test]
fn placeholder_reflection_is_available_even_when_the_attribute_does_not_apply() {
    let realm = realm("<input id='hidden' type='hidden'><input id='button' type='button'>");

    assert_eq!(
        realm.evaluate_script(
            "var hidden = document.getElementById('hidden'); \
             var button = document.getElementById('button'); \
             hidden.placeholder = 'hidden hint'; button.setAttribute('placeholder', 'button hint'); \
             hidden.placeholder === 'hidden hint' && button.placeholder === 'button hint' && \
               hidden.getAttribute('placeholder') === 'hidden hint' && \
               button.getAttribute('placeholder') === 'button hint'",
        ),
        Ok(Value::Boolean(true))
    );
}

#[test]
fn placeholder_dom_string_reflection_preserves_line_breaks() {
    let realm = realm("<input id='input'>");

    assert_eq!(
        realm.evaluate_script(
            "var input = document.getElementById('input'); \
             input.placeholder = 'line\\nfeed\\rreturn'; \
             input.placeholder === 'line\\nfeed\\rreturn' && \
               input.getAttribute('placeholder') === 'line\\nfeed\\rreturn'",
        ),
        Ok(Value::Boolean(true))
    );
}
