//! Regression coverage for `HTMLSelectElement.add`.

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
fn add_appends_and_inserts_before_numeric_and_element_references() {
    let realm = realm("<select id='s'><option id='a'>A</option><option id='b'>B</option></select>");
    assert_eq!(
        realm.evaluate_script(
            "var s=document.getElementById('s'); var c=document.createElement('option'); c.setAttribute('id','c'); s.add(c); var d=document.createElement('option'); d.setAttribute('id','d'); s.add(d,0); var e=document.createElement('option'); e.setAttribute('id','e'); s.add(e,document.getElementById('b')); s.children[0].getAttribute('id')==='d' && s.children[1].getAttribute('id')==='a' && s.children[2].getAttribute('id')==='e' && s.children[3].getAttribute('id')==='b' && s.children[4].getAttribute('id')==='c'",
        ),
        Ok(Value::Boolean(true))
    );
}

#[test]
fn add_appends_for_null_or_out_of_range_and_rejects_other_elements() {
    let realm = realm("<select id='s'><option id='a'>A</option></select>");
    assert_eq!(
        realm.evaluate_script(
            "var s=document.getElementById('s'); var b=document.createElement('option'); b.setAttribute('id','b'); s.add(b,null); var c=document.createElement('option'); c.setAttribute('id','c'); s.add(c,99); s.lastElementChild.getAttribute('id')==='c'",
        ),
        Ok(Value::Boolean(true))
    );
    assert!(
        realm
            .evaluate_script("s.add(document.createElement('div'))")
            .is_err()
    );
}
