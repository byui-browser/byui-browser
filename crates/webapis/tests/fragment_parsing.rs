//! Markup parsing through `Element.innerHTML` and `Range`.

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

fn assert_true(realm: &Realm, source: &str) {
    assert_eq!(
        realm.evaluate_script(source).unwrap(),
        Value::Boolean(true),
        "{source}"
    );
}

#[test]
fn inner_html_replaces_children_with_parsed_nodes() {
    let realm = realm("<html><body><ul id='list'><li id='old'>old</li></ul></body></html>");
    for source in [
        "var list = document.getElementById('list'); var old = document.getElementById('old');\
         list.innerHTML = '<li class=\"s\">w<b>eather</b></li><li>we &amp; you</li>';\
         list.children.length === 2 && old.parentNode === null &&\
         list.firstElementChild.className === 's' &&\
         list.firstElementChild.querySelector('b').textContent === 'eather' &&\
         list.children[1].textContent === 'we & you'",
        "document.getElementById('list').innerHTML ===\
         '<li class=\"s\">w<b>eather</b></li><li>we &amp; you</li>'",
        "document.querySelectorAll('#list li').length === 2",
        "var list = document.getElementById('list'); list.innerHTML = ''; list.childNodes.length === 0",
        "var list = document.getElementById('list'); list.innerHTML = null; list.innerHTML === ''",
    ] {
        assert_true(&realm, source);
    }
}

#[test]
fn ranges_select_nodes_and_parse_contextual_fragments() {
    let realm = realm("<html><body><p id='p'>ab<i id='i'>c</i></p></body></html>");
    for source in [
        "var r = document.createRange(); r.collapsed && r.startOffset === 0 && r instanceof Object",
        "var r = document.createRange(); var i = document.getElementById('i'); r.selectNode(i);\
         r.startContainer === document.getElementById('p') && r.startOffset === 1 &&\
         r.endOffset === 2 && !r.collapsed && r.commonAncestorContainer === document.getElementById('p')",
        "var r = document.createRange(); r.selectNodeContents(document.getElementById('p'));\
         r.startOffset === 0 && r.endOffset === 2",
        "var r = document.createRange(); r.selectNode(document.body);\
         var f = r.createContextualFragment('<div class=\"row\"><span>w</span>eather</div>text');\
         f.nodeType === 11 && f.childNodes.length === 2 && f.firstChild.className === 'row' &&\
         f.firstChild.textContent === 'weather' && f.firstChild.parentNode === f",
        "var r = document.createRange(); var f = r.createContextualFragment('<b id=\"new\">x</b>');\
         document.body.appendChild(f); document.getElementById('new').textContent === 'x'",
        "var r = document.createRange(); r.setStart(document.getElementById('p'), 1); r.collapse(true);\
         var c = r.cloneRange(); c.startOffset === 1 && c.collapsed",
        "Range.START_TO_END === 1 && new Range().collapsed",
        "var caught = ''; try { document.createRange().selectNode(document); } catch (e) { caught = e.name; }\
         caught === 'InvalidNodeTypeError'",
    ] {
        assert_true(&realm, source);
    }
}

#[test]
fn text_nodes_move_between_documents_with_their_wrappers() {
    let realm = realm("<html><body><p id='p'>x</p></body></html>");
    for source in [
        "var inert = document.implementation.createHTMLDocument('');\
         var text = document.createTextNode('moved'); var span = inert.createElement('span');\
         span.appendChild(text);\
         text.parentNode === span && span.firstChild === text && span.textContent === 'moved' &&\
         text.ownerDocument === inert && text.data === 'moved'",
        "var inert = document.implementation.createHTMLDocument('');\
         var owned = document.getElementById('p').firstChild; inert.body.appendChild(owned);\
         document.getElementById('p').childNodes.length === 0 && inert.body.textContent === 'x'",
        "var inert = document.implementation.createHTMLDocument(''); var caught = '';\
         try { inert.body.appendChild(document.createElement('b')); } catch (e) { caught = e.name; }\
         caught === 'NotSupportedError'",
    ] {
        assert_true(&realm, source);
    }
}
