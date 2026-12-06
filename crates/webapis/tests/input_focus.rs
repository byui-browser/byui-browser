use html::parse_raw_html;
use js::{Realm, Value};
use webapis::{Document, register_document};

fn realm_with(markup: &str) -> Realm {
    let mut realm = Realm::new();
    register_document(
        &mut realm,
        Document::from_html_document(&parse_raw_html(markup.to_owned())),
    )
    .unwrap();
    realm
}

#[test]
fn input_focus_uses_document_active_element_and_html_focusability() {
    let realm = realm_with(
        "<input id='first'><input id='readonly' readonly><input id='hidden' type='hidden'>\
         <input id='disabled' disabled><input id='second'>",
    );

    let result = realm
        .evaluate_script(
            "var log = ''; \
             var first = document.getElementById('first'); \
             var readonly = document.getElementById('readonly'); \
             var hidden = document.getElementById('hidden'); \
             var disabled = document.getElementById('disabled'); \
             var second = document.getElementById('second'); \
             first.addEventListener('focus', () => { log += 'first-focus;'; }); \
             first.addEventListener('blur', () => { log += 'first-blur;'; }); \
             readonly.addEventListener('focus', () => { log += 'readonly-focus;'; }); \
             second.addEventListener('focus', () => { log += 'second-focus;'; }); \
             first.focus(); first.focus(); \
             hidden.focus(); disabled.focus(); readonly.focus(); \
             second.focus(); \
             (document.activeElement === second) + '|' + log",
        )
        .unwrap();

    assert_eq!(
        result,
        Value::String("true|first-focus;first-blur;readonly-focus;second-focus;".into(),)
    );
}
