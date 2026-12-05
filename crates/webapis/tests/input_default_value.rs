//! Regression coverage for `HTMLInputElement.defaultValue`.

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
fn default_value_reflects_and_mutates_the_value_attribute() {
    let realm = realm("<input id='input' value='initial'>");

    assert_eq!(
        realm.evaluate_script(
            "var input = document.getElementById('input'); \
             input.defaultValue === 'initial' && input.value === 'initial' && \
             (input.defaultValue = 42) === 42 && \
             input.defaultValue === '42' && input.getAttribute('value') === '42' && \
             input.value === '42'",
        ),
        Ok(Value::Boolean(true))
    );
}

#[test]
fn default_value_does_not_replace_a_dirty_current_value() {
    let realm = realm("<input id='input' value='initial'>");

    assert_eq!(
        realm.evaluate_script(
            "var input = document.getElementById('input'); \
             input.value = 'edited'; input.defaultValue = 'new default'; \
             input.value === 'edited' && input.defaultValue === 'new default' && \
             input.getAttribute('value') === 'new default'",
        ),
        Ok(Value::Boolean(true))
    );
}

#[test]
fn clean_current_value_tracks_direct_value_attribute_mutations() {
    let realm = realm("<input id='input' value='initial'>");

    assert_eq!(
        realm.evaluate_script(
            "var input = document.getElementById('input'); \
             input.setAttribute('value', 'changed'); input.value === 'changed' && \
             input.setAttribute('value', ''); input.defaultValue === '' && input.value === ''",
        ),
        Ok(Value::Boolean(true))
    );
}
