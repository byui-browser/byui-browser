//! `document.createElementNS()`.

use js::{Realm, Value};
use webapis::{Document, register_document};

#[test]
fn create_element_ns_creates_svg_and_html_elements() {
    let mut realm = Realm::new();
    register_document(
        &mut realm,
        Document::from_html_document(&html::parse_raw_html("<html><body></body></html>")),
    )
    .unwrap();
    for source in [
        "var svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');\
         var path = document.createElementNS('http://www.w3.org/2000/svg', 'path');\
         path.setAttribute('d', 'M0 0'); svg.appendChild(path); document.body.appendChild(svg);\
         svg.namespaceURI === 'http://www.w3.org/2000/svg' && path.parentNode === svg &&\
         document.body.innerHTML === '<svg><path d=\"M0 0\"></path></svg>'",
        "document.createElementNS('http://www.w3.org/2000/svg', 'foreignObject').localName === 'foreignObject'",
        "var div = document.createElementNS('http://www.w3.org/1999/xhtml', 'div');\
         div.namespaceURI === 'http://www.w3.org/1999/xhtml' && div.tagName === 'DIV'",
        "document.createElementNS('http://www.w3.org/2000/svg', 'svg:rect').localName === 'rect'",
    ] {
        assert_eq!(
            realm.evaluate_script(source).unwrap(),
            Value::Boolean(true),
            "{source}"
        );
    }
}
