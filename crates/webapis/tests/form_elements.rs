//! Regression coverage for `HTMLFormElement.elements`.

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
fn elements_excludes_non_listed_and_unowned_nodes() {
    let realm = realm(
        "<form id='f'><label>name</label><input id='a' name='a'><select id='b'></select>\
         <textarea id='c'></textarea><div id='nope'></div></form>\
         <button id='d' form='f'></button><input id='other' form='missing'>",
    );

    assert_eq!(
        realm
            .evaluate_script(
                "const e = document.getElementById('f').elements;\
                 e.length === 4 && e[0].getAttribute('id') === 'a' &&\
                 e[1].getAttribute('id') === 'b' && e[2].getAttribute('id') === 'c' &&\
                 e[3].getAttribute('id') === 'd' && e.item(4) === null"
            )
            .unwrap(),
        Value::Boolean(true)
    );
}

#[test]
fn elements_is_live_and_named_item_uses_id_or_name() {
    let realm = realm("<form id='f'><input id='by-id'><input id='by-name' name='by-name'></form>");

    assert_eq!(
        realm
            .evaluate_script(
                "const form = document.getElementById('f');\
                 const old = form.elements;\
                 form.appendChild(document.createElement('input'));\
                 old === form.elements && old.length === 3 && old[2] !== null &&\
                 old.namedItem('by-id') === document.getElementById('by-id') &&\
                 old.namedItem('by-name') === document.getElementById('by-name')"
            )
            .unwrap(),
        Value::Boolean(true)
    );
}
