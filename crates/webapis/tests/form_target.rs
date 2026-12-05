//! Regression tests for `HTMLFormElement.target`.

use html::parse_raw_html;
use js::{Realm, Value};
use webapis::{Document, register_document};

fn realm(markup: &str) -> Realm {
    let mut realm = Realm::new();
    register_document(
        &mut realm,
        Document::from_html_document(&parse_raw_html(markup.into())),
    )
    .unwrap();
    realm
}

fn assert_script(realm: &mut Realm, script: &str) {
    assert_eq!(
        realm.evaluate_script(script),
        Ok(Value::Boolean(true)),
        "{script}"
    );
}

#[test]
fn target_reflects_the_content_attribute_and_defaults_to_empty() {
    let mut realm = realm("<form id='missing'></form><form id='named' target='_blank'></form>");

    assert_script(
        &mut realm,
        "document.getElementById('missing').target === '' && \
         document.getElementById('named').target === '_blank'",
    );
}

#[test]
fn target_setter_stringifies_and_updates_the_content_attribute() {
    let mut realm = realm("<form id='form'></form>");

    assert_script(
        &mut realm,
        "var form = document.getElementById('form'); \
         form.target = 42; \
         var number = form.target === '42' && form.getAttribute('target') === '42'; \
         form.target = null; \
         number && form.target === 'null' && form.getAttribute('target') === 'null'",
    );
}

#[test]
fn target_reads_live_attribute_changes_and_is_form_only() {
    let mut realm = realm("<form id='form' target='_self'></form><div id='div'></div>");

    assert_script(
        &mut realm,
        "var form = document.getElementById('form'); \
         form.setAttribute('TARGET', '_parent'); \
         form.target === '_parent' && \
         document.getElementById('div').target === undefined",
    );
}
