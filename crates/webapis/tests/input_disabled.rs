//! Regression coverage for `HTMLInputElement.disabled`.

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
fn disabled_reflects_presence_and_uses_javascript_boolean_conversion() {
    let realm = realm("<input id='input'>");

    assert_eq!(
        realm.evaluate_script(
            "var input = document.getElementById('input');\
             var initial = !input.disabled && !input.hasAttribute('disabled');\
             input.disabled = 'false';\
             var string_truthy = input.disabled && input.hasAttribute('disabled') &&\
               input.getAttribute('disabled') === '';\
             input.disabled = 0;\
             var number_falsy = !input.disabled && !input.hasAttribute('disabled');\
             input.setAttribute('disabled', 'false');\
             var presence_only = input.disabled;\
             input.disabled = false;\
             initial && string_truthy && number_falsy && presence_only && !input.disabled",
        ),
        Ok(Value::Boolean(true))
    );
}
