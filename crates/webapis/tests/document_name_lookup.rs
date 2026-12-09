//! `document.getElementsByName()` through the script bindings.

use js::{Realm, Value};
use webapis::{Document, register_document};

fn realm(markup: &str) -> Realm {
    let mut realm = Realm::new();
    register_document(
        &mut realm,
        Document::from_html_document(&html::parse_raw_html(markup)),
    )
    .unwrap();
    realm
}

#[test]
fn name_lookup_matches_exact_name_attributes_in_tree_order() {
    let realm = realm(
        "<html><head><meta name='q' id='m'></head><body><form><textarea name='q' id='t'></textarea><input name='Q' id='upper'></form><p id='x'></p></body></html>",
    );
    for source in [
        "document.getElementsByName('q').length === 2",
        "document.getElementsByName('q')[0] === document.getElementById('m')",
        "document.getElementsByName('q').item(1) === document.getElementById('t')",
        "document.getElementsByName('Q')[0] === document.getElementById('upper')",
        "document.getElementsByName('missing').length === 0",
        "var caught = false; try { document.getElementsByName(); } catch (e) { caught = e.name === 'TypeError'; } caught",
    ] {
        assert_eq!(
            realm.evaluate_script(source).unwrap(),
            Value::Boolean(true),
            "{source}"
        );
    }
}
