use html::parse_raw_html;
use js::{Object, Realm, Value};
use webapis::{Document, register_document_with_location};

fn realm(markup: &str) -> Realm {
    let mut realm = Realm::new();
    let location = Object::new();
    location.set(
        "href",
        Value::String("https://example.test/current/page.html".into()),
    );
    register_document_with_location(
        &mut realm,
        Document::from_html_document(&parse_raw_html(markup.into())),
        location,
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
fn action_getter_resolves_url_and_falls_back_to_document_url() {
    let mut realm = realm(
        "<form id='missing'></form><form id='empty' action=''></form>\
         <form id='relative' action='../submit?x=1'></form>\
         <form id='absolute' action='https://other.test/post'></form>",
    );
    assert_script(
        &mut realm,
        "document.getElementById('missing').action === 'https://example.test/current/page.html' && \
         document.getElementById('empty').action === 'https://example.test/current/page.html' && \
         document.getElementById('relative').action === 'https://example.test/submit?x=1' && \
         document.getElementById('absolute').action === 'https://other.test/post'",
    );
}

#[test]
fn action_uses_document_base_url_but_empty_uses_document_url() {
    let mut realm = realm(
        "<head><base href='/forms/'></head><body>\
         <form id='relative' action='send'></form><form id='empty' action=''></form></body>",
    );
    assert_script(
        &mut realm,
        "document.getElementById('relative').action === 'https://example.test/forms/send' && \
         document.getElementById('empty').action === 'https://example.test/current/page.html'",
    );
}

#[test]
fn action_setter_reflects_raw_attribute_and_reads_live_changes() {
    let mut realm = realm("<form id='f'></form>");
    assert_script(
        &mut realm,
        "var f = document.getElementById('f'); \
         f.action = '../next'; \
         var first = f.getAttribute('action') === '../next' && \
             f.action === 'https://example.test/next'; \
         f.setAttribute('action', '/updated'); \
         var second = f.action === 'https://example.test/updated'; \
         f.action = ''; \
         first && second && f.getAttribute('action') === '' && \
             f.action === 'https://example.test/current/page.html'",
    );
}

#[test]
fn invalid_url_returns_attribute_and_detached_forms_have_action() {
    let mut realm = realm("<form id='invalid' action='http://['></form><div id='other'></div>");
    assert_script(
        &mut realm,
        "var invalid = document.getElementById('invalid'); \
         var detached = document.createElement('form'); \
         detached.action = 42; \
         invalid.action === 'http://[' && \
         detached.getAttribute('action') === '42' && \
         detached.action === 'https://example.test/current/42' && \
         document.getElementById('other').action === undefined",
    );
}
