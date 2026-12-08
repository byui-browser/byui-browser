//! `Element.setAttribute()` converts its arguments to strings.

use js::{Realm, Value};
use webapis::{Document, register_document};

#[test]
fn set_attribute_converts_non_string_values() {
    let mut realm = Realm::new();
    register_document(
        &mut realm,
        Document::from_html_document(&html::parse_raw_html(
            "<html><body><li id='o'></li></body></html>",
        )),
    )
    .unwrap();
    assert_eq!(
        realm.evaluate_script(
            "var o = document.getElementById('o');\
             o.setAttribute('aria-selected', false); o.setAttribute('data-index', 3);\
             o.setAttribute('data-ratio', 1.5); o.setAttribute('data-none', null);\
             var threw = ''; try { o.setAttribute('x'); } catch (e) { threw = e.name; }\
             [o.getAttribute('aria-selected'), o.getAttribute('data-index'),\
              o.getAttribute('data-ratio'), o.getAttribute('data-none'), threw].join()"
        ),
        Ok(Value::String("false,3,1.5,null,TypeError".into()))
    );
}
