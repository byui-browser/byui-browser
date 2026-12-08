//! `document.createTreeWalker()`, `NodeFilter`, and `XMLSerializer`.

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

fn assert_string(realm: &Realm, source: &str, expected: &str) {
    assert_eq!(
        realm.evaluate_script(source).unwrap(),
        Value::String(expected.into()),
        "{source}"
    );
}

const TREE: &str = "<html><body><div id='root'><p id='a'>one<b id='b'>two</b></p>\
                    <!--note--><script id='s'>x</script><p id='c'>three</p></div></body></html>";

#[test]
fn walkers_visit_nodes_in_tree_order_with_what_to_show_and_filters() {
    let realm = realm(TREE);
    let describe = "function d(n) { return n === null ? 'null' : n.nodeType === 1 ? n.id : n.nodeType === 3 ? '#' + n.data : '!' + n.nodeType; }";
    assert_string(
        &realm,
        &format!(
            "{describe} var w = document.createTreeWalker(document.getElementById('root'));\
             var out = []; for (var n = w.nextNode(); n; n = w.nextNode()) out.push(d(n)); out.join()"
        ),
        "a,#one,b,#two,!8,s,#x,c,#three",
    );
    assert_string(
        &realm,
        &format!(
            "{describe} var w = document.createTreeWalker(document.getElementById('root'), NodeFilter.SHOW_ELEMENT,\
               function (n) {{ return n.id === 's' ? NodeFilter.FILTER_REJECT : n.id === 'a' ? NodeFilter.FILTER_SKIP : NodeFilter.FILTER_ACCEPT; }});\
             var out = []; for (var n = w.nextNode(); n; n = w.nextNode()) out.push(d(n));\
             out.push(d(w.previousNode()), d(w.previousNode()), d(w.currentNode)); out.join()"
        ),
        "b,c,b,root,root",
    );
    assert_string(
        &realm,
        &format!(
            "{describe} var w = document.createTreeWalker(document.getElementById('root'), 1 | 4,\
               {{ acceptNode: function (n) {{ return 1; }} }});\
             [d(w.firstChild()), d(w.firstChild()), d(w.nextSibling()), d(w.parentNode()),\
              d(w.nextSibling()), d(w.lastChild()), d(w.parentNode()), d(w.parentNode())].join()"
        ),
        "a,#one,b,a,s,#x,s,root",
    );
}

#[test]
fn sanitizer_style_copy_through_a_walker_and_serializer_round_trips() {
    // The shape of Google's Closure HTML sanitizer: parse with a range,
    // walk elements and text, rebuild in an inert document, serialize.
    let realm = realm("<html><body></body></html>");
    assert_string(
        &realm,
        "var inert = document.implementation.createHTMLDocument('');\
         var range = inert.createRange(); range.selectNode(inert.body);\
         var source = range.createContextualFragment('<span class=\"x\">w<b>eather</b></span><img src=a onerror=bad()>');\
         var walker = document.createTreeWalker(source, 5, function (n) {\
           return n.nodeType === 3 || n.tagName !== 'IMG' ? 1 : 2; });\
         var out = inert.createDocumentFragment(), parent = out;\
         for (var n = walker.nextNode(); n !== null;) {\
           var copy = n.nodeType === 3 ? document.createTextNode(n.data) : inert.createElement(n.tagName.toLowerCase());\
           if (n.nodeType === 1) for (var a of n.attributes) if (a.name === 'class') copy.setAttribute('class', a.value);\
           parent.appendChild(copy);\
           if (n = walker.firstChild()) parent = copy;\
           else for (; !(n = walker.nextSibling()) && (n = walker.parentNode());) parent = parent.parentNode;\
         }\
         inert.body.appendChild(out);\
         var html = new XMLSerializer().serializeToString(inert.body);\
         html.slice(html.indexOf('>') + 1, html.lastIndexOf('</'))",
        "<span class=\"x\">w<b>eather</b></span>",
    );
}
