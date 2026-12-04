//! Regression coverage for `HTMLFormElement.method`.

use html::parse_raw_html;
use js::{Realm, Value};
use webapis::{Document, register_document};

fn realm_with(markup: &str) -> Realm {
    let mut realm = Realm::new();
    register_document(
        &mut realm,
        Document::from_html_document(&parse_raw_html(markup.to_owned())),
    )
    .unwrap();
    realm
}

#[test]
fn method_reflects_supported_keywords_and_defaults_invalid_values_to_get() {
    let realm = realm_with(
        "<form id='missing'></form><form id='post' method='POST'></form>\
         <form id='dialog' method='dialog'></form><form id='invalid' method='put'></form>\
         <form id='whitespace' method=' post '></form>",
    );

    assert_eq!(
        realm.evaluate_script(
            "var missing = document.getElementById('missing').method;\
             var post = document.getElementById('post').method;\
             var dialog = document.getElementById('dialog').method;\
             var invalid = document.getElementById('invalid').method;\
             var whitespace = document.getElementById('whitespace').method;\
             missing === 'get' && post === 'post' && dialog === 'dialog' &&\
             invalid === 'get' && whitespace === 'get'",
        ),
        Ok(Value::Boolean(true))
    );
}

#[test]
fn method_setter_reflects_raw_value_and_getter_reapplies_keyword_rules() {
    let realm = realm_with("<form id='form'></form>");

    assert_eq!(
        realm.evaluate_script(
            "var form = document.getElementById('form');\
             form.method = 'PoSt';\
             var supported = form.method === 'post' && form.getAttribute('method') === 'PoSt';\
             form.method = 'put';\
             var invalid = form.method === 'get' && form.getAttribute('method') === 'put';\
             form.method = null;\
             supported && invalid && form.method === 'get' && form.getAttribute('method') === 'null'",
        ),
        Ok(Value::Boolean(true))
    );

    assert_eq!(
        realm.evaluate_script(
            "var form = document.getElementById('form');\
             form.setAttribute('method', 'DIALOG');\
             form.method",
        ),
        Ok(Value::String("dialog".into()))
    );
}
