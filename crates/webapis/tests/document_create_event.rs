//! `document.createEvent()` and the legacy `init*Event()` methods.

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
fn custom_events_from_create_event_bubble_with_their_detail() {
    // The pattern Google's wiz framework uses to route component actions.
    let realm = realm("<html><body><div id='outer'><span id='inner'></span></div></body></html>");
    assert_true(
        &realm,
        "var seen = [];\
         document.getElementById('outer').addEventListener('_custom', function (e) {\
           seen.push(e.detail._type + ':' + e.bubbles + ':' + e.cancelable + ':' + (e.target.id));\
         });\
         var e = document.createEvent('CustomEvent');\
         var fresh = e.type === '' && e instanceof CustomEvent && e instanceof Event && e.isTrusted !== true;\
         e.initCustomEvent('_custom', true, false, {_type: 'DkpM0b'});\
         document.getElementById('inner').dispatchEvent(e);\
         fresh && seen.join() === 'DkpM0b:true:false:inner'",
    );
}

#[test]
fn legacy_names_map_to_interfaces_case_insensitively() {
    let realm = realm("<html><body></body></html>");
    for source in [
        "document.createEvent('HTMLEvents') instanceof Event",
        "document.createEvent('events').constructor === Event",
        "document.createEvent('UIEvents') instanceof UIEvent",
        "document.createEvent('MouseEvents') instanceof MouseEvent",
        "document.createEvent('keyboardevent') instanceof KeyboardEvent",
        "document.createEvent('FocusEvent') instanceof FocusEvent",
        "var caught = ''; try { document.createEvent('NoSuchEvent'); } catch (e) { caught = e.name; } caught === 'NotSupportedError'",
        "var caught = ''; try { document.createEvent(); } catch (e) { caught = e.name; } caught === 'TypeError'",
    ] {
        assert_true(&realm, source);
    }
}

#[test]
fn init_methods_set_event_fields() {
    let realm = realm("<html><body><a id='a'></a></body></html>");
    for source in [
        "var e = document.createEvent('HTMLEvents'); e.initEvent('ping', true, true);\
         var got = false; document.body.addEventListener('ping', function (ev) { got = ev.cancelable; });\
         document.getElementById('a').dispatchEvent(e); got",
        "var m = document.createEvent('MouseEvents');\
         m.initMouseEvent('click', true, true, window, 1, 10, 20, 30, 40, true, false, true, false, 2, null);\
         [m.type, m.bubbles, m.detail, m.screenX, m.screenY, m.clientX, m.clientY, m.ctrlKey, m.altKey,\
          m.shiftKey, m.metaKey, m.button, m.relatedTarget, m.getModifierState('Shift')].join() ===\
          'click,true,1,10,20,30,40,true,false,true,false,2,,true'",
        "var k = document.createEvent('KeyboardEvent');\
         k.initKeyboardEvent('keydown', true, false, null, 'a', 0, false, true, false, false);\
         k.type + k.key + k.altKey + k.ctrlKey === 'keydownatruefalse'",
        "var u = document.createEvent('UIEvents'); u.initUIEvent('resize', false, false, null, 7);\
         u.type === 'resize' && u.detail === 7",
    ] {
        assert_true(&realm, source);
    }
}
