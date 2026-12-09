use std::sync::{Arc, Mutex};

use html::parse_raw_html;
use js::{Realm, Value};
use webapis::{
    Document, dispatch_animation_event_live, register_location_with_navigation,
    register_shared_document_with_location,
};

#[test]
fn animation_events_reach_element_and_ancestor_listeners_with_their_fields() {
    let mut realm = Realm::new();
    register_location_with_navigation(
        &mut realm,
        net::Url::parse("https://example.test/").unwrap(),
        Arc::new(|_, _| {}),
    )
    .unwrap();
    let location = match realm.registered_global_value("location").unwrap() {
        Value::Object(location) => location,
        value => panic!("unexpected location: {value:?}"),
    };
    let document = Arc::new(Mutex::new(Document::from_html_document(&parse_raw_html(
        "<div id='outer'><div id='box'></div></div>",
    ))));
    register_shared_document_with_location(&mut realm, Arc::clone(&document), location).unwrap();
    realm
        .evaluate_script(
            "var log = [];\
             var box = document.getElementById('box');\
             box.addEventListener('animationstart', e => log.push('box:' + e.type + ':' + e.animationName + ':' + e.elapsedTime + ':[' + e.pseudoElement + ']'));\
             document.getElementById('outer').addEventListener('animationend', e => log.push('outer:' + e.type + ':' + e.target.id + ':' + e.elapsedTime));\
             box.onanimationiteration = e => log.push('handler:' + e.elapsedTime);",
        )
        .unwrap();
    let node = document
        .lock()
        .unwrap()
        .get_element_by_id("box")
        .unwrap()
        .node;
    for (event_type, elapsed) in [
        ("animationstart", 0.5),
        ("animationiteration", 2.0),
        ("animationend", 4.0),
    ] {
        dispatch_animation_event_live(&document, node, event_type, "spin", elapsed, "").unwrap();
    }
    assert_eq!(
        realm.evaluate_script("log.join('|')"),
        Ok(Value::String(
            "box:animationstart:spin:0.5:[]|handler:2|outer:animationend:box:4".into()
        ))
    );
}
