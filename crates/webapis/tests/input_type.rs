//! Regression coverage for `HTMLInputElement.type`.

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
fn type_reflects_supported_keywords_and_defaults_invalid_values() {
    let realm = realm(
        "<input id='missing'><input id='known' type='DaTeTiMe-LoCaL'>\
         <input id='invalid' type='datetime'><input id='empty' type=''>",
    );

    assert_eq!(
        realm.evaluate_script(
            "var missing = document.getElementById('missing').type; \
             var known = document.getElementById('known').type; \
             var invalid = document.getElementById('invalid').type; \
             var empty = document.getElementById('empty').type; \
             missing + '|' + known + '|' + invalid + '|' + empty",
        ),
        Ok(Value::String("text|datetime-local|text|text".into()))
    );
}

#[test]
fn type_setter_uses_dom_mutation_and_preserves_raw_attribute_value() {
    let realm = realm("<input id='input'>");

    assert_eq!(
        realm.evaluate_script(
            "var input = document.getElementById('input'); \
             input.type = 'CHECKBOX'; \
             var known = input.type === 'checkbox' && input.getAttribute('type') === 'CHECKBOX'; \
             input.type = 'not-a-type'; \
             known && input.type === 'text' && input.getAttribute('type') === 'not-a-type'",
        ),
        Ok(Value::Boolean(true))
    );
}

#[test]
fn type_getter_tracks_direct_content_attribute_mutations() {
    let realm = realm("<input id='input' type='text'>");

    assert_eq!(
        realm.evaluate_script(
            "var input = document.getElementById('input'); \
             input.setAttribute('type', 'RADIO'); \
             input.type === 'radio' && input.getAttribute('type') === 'RADIO'",
        ),
        Ok(Value::Boolean(true))
    );
}
