//! Typing into form controls, form submission, and link activation through
//! a live page session, with local fixtures only.

use std::sync::{Arc, Mutex};

use browser::{BrowserRuntime, KeyInput, KeyModifiers, Page, PageResources, PageSession};
use js::Value;
use webapis::{AlertSink, ConsoleSink, NavigationBehavior};

struct Quiet;

impl ConsoleSink for Quiet {
    fn log(&self, _message: &str) {}
}

impl AlertSink for Quiet {
    fn alert(&self, _message: &str) {}
}

type Navigations = Arc<Mutex<Vec<(String, NavigationBehavior)>>>;

/// Opens `page` and returns its session plus every navigation it requests.
fn open(page: &Page) -> (PageSession, Navigations) {
    let navigations: Navigations = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&navigations);
    let controller = Arc::new(
        net::RequestController::builder(net::Config::default())
            .build()
            .expect("network client"),
    );
    let session = BrowserRuntime::in_memory()
        .open_page_with_navigation(
            page,
            Arc::new(Quiet),
            Arc::new(Quiet),
            controller,
            browser::security_context_for_url(&page.url),
            Arc::new(move |url, behavior| {
                captured.lock().unwrap().push((url.to_string(), behavior));
            }),
        )
        .expect("page scripts should run");
    (session, navigations)
}

fn page(url: &str, html: &str, script: &str) -> Page {
    Page {
        url: url.into(),
        html: html.into(),
        stylesheets: Vec::new(),
        scripts: vec![script.into()],
        resources: PageResources::default(),
    }
}

fn node(session: &PageSession, id: &str) -> html::NodeID {
    session
        .live_document()
        .get_element_by_id(id)
        .unwrap_or_else(|| panic!("no element #{id}"))
}

fn eval(session: &PageSession, source: &str) -> Value {
    session
        .evaluate_script(source)
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn press(session: &PageSession, key: &str) {
    let input = KeyInput::new(key);
    session.press_key(&input).expect("key press");
    session.release_key(&input).expect("key release");
}

/// The Google homepage form, as served to this browser.
const GOOGLE_FORM: &str = "<form action=\"/search\" name=\"f\"><table><tr><td>\
    <input name=\"ie\" value=\"ISO-8859-1\" type=\"hidden\">\
    <input value=\"en\" name=\"hl\" type=\"hidden\">\
    <input name=\"source\" type=\"hidden\" value=\"hp\">\
    <input name=\"biw\" type=\"hidden\"><input name=\"bih\" type=\"hidden\">\
    <div class=\"ds\"><input class=\"lst\" autocomplete=\"off\" value=\"\" title=\"Google Search\" \
    maxlength=\"2048\" name=\"q\" size=\"57\"></div>\
    <span><input class=\"lsb\" value=\"Google Search\" name=\"btnG\" type=\"submit\"></span>\
    <span><input class=\"lsb\" id=\"lucky\" value=\"I'm Feeling Lucky\" name=\"btnI\" type=\"submit\">\
    <input value=\"AHSINF\" name=\"iflsig\" type=\"hidden\"></span>\
    </td></tr></table><input id=\"gbv\" name=\"gbv\" type=\"hidden\" value=\"1\"></form>";

fn google_page() -> Page {
    let mut page = page(
        "https://www.google.com/",
        GOOGLE_FORM,
        "document.getElementsByTagName('input')[5].focus();",
    );
    page.resources.character_encoding = Some("ISO-8859-1".into());
    page
}

#[test]
fn typing_rust_and_pressing_enter_submits_the_google_form() {
    let (session, navigations) = open(&google_page());
    let query = session.focused_element().expect("the script focused q");
    assert_eq!(
        session.focused_text_control().map(|state| state.node),
        Some(query)
    );
    session.type_text("rust").unwrap();
    assert_eq!(
        eval(&session, "document.getElementsByTagName('input')[5].value"),
        Value::String("rust".into())
    );
    press(&session, "Enter");
    let navigations = navigations.lock().unwrap();
    assert_eq!(
        navigations.as_slice(),
        [(
            "https://www.google.com/search?ie=ISO-8859-1&hl=en&source=hp&biw=&bih=&q=rust\
             &btnG=Google+Search&iflsig=AHSINF&gbv=1"
                .to_owned(),
            NavigationBehavior::Auto
        )]
    );
}

#[test]
fn form_data_uses_the_document_encoding() {
    let (session, navigations) = open(&google_page());
    session.type_text("café au lait").unwrap();
    press(&session, "Enter");
    let url = navigations.lock().unwrap()[0].0.clone();
    assert!(url.contains("&q=caf%E9+au+lait&"), "{url}");

    // Without a declared charset the page is UTF-8.
    let mut utf8 = google_page();
    utf8.resources.character_encoding = None;
    let (session, navigations) = open(&utf8);
    session.type_text("café").unwrap();
    press(&session, "Enter");
    let url = navigations.lock().unwrap()[0].0.clone();
    assert!(url.contains("&q=caf%C3%A9&"), "{url}");
}

#[test]
fn clicking_the_second_submit_button_sends_its_name() {
    let (session, navigations) = open(&google_page());
    session.type_text("rust").unwrap();
    session
        .dispatch_click_at_with_modifiers(node(&session, "lucky"), KeyModifiers::default())
        .unwrap();
    let url = navigations.lock().unwrap()[0].0.clone();
    assert!(url.contains("&q=rust&btnI=I%27m+Feeling+Lucky&"), "{url}");
    assert!(!url.contains("btnG"), "{url}");
}

#[test]
fn canceled_submit_event_prevents_navigation() {
    let html = "<form id='form' action='/go'><input id='text' name='t'>\
                <button id='send' name='b' value='1'>Send</button></form>";
    let script = "var submits = ''; var count = 0; \
        document.getElementById('form').addEventListener('submit', function (event) { \
            submits = submits + (count ? ',' : '') + (event.submitter ? event.submitter.getAttribute('id') : 'none'); \
            count = count + 1; \
            event.preventDefault(); \
        });";
    let (session, navigations) = open(&page("https://example.test/page", html, script));
    session.focus_at(Some(node(&session, "text"))).unwrap();
    session.type_text("x").unwrap();
    press(&session, "Enter");
    eval(&session, "document.getElementById('form').requestSubmit()");
    session
        .dispatch_click_at(node(&session, "send"))
        .expect("click");
    assert_eq!(
        eval(&session, "submits"),
        Value::String("send,none,send".into())
    );
    assert!(navigations.lock().unwrap().is_empty());

    // `form.submit()` skips the submit event and navigates.
    eval(&session, "document.getElementById('form').submit()");
    assert_eq!(
        navigations.lock().unwrap().as_slice(),
        [(
            "https://example.test/go?t=x".to_owned(),
            NavigationBehavior::Auto
        )]
    );
    assert_eq!(eval(&session, "count"), Value::Number(3.0));
}

#[test]
fn entry_list_includes_only_successful_controls() {
    let html = "<form id='form' action='search'>\
        <input name='a' value='1'><input name='disabled' value='x' disabled>\
        <input type='checkbox' name='c1' checked><input type='checkbox' name='c2' value='no'>\
        <input type='radio' name='r' value='one'><input type='radio' name='r' value='two' checked>\
        <select name='s'><option>first</option><option value='second' selected>Second</option></select>\
        <select name='m' multiple><option selected>x</option><option>y</option><option selected>z</option></select>\
        <textarea name='t'>line1\nline2</textarea>\
        <fieldset disabled><input name='inside' value='no'></fieldset>\
        <input name='' value='unnamed'><button type='button' name='plain'>B</button>\
        <input type='submit' name='go' value='Go'></form>\
        <input form='form' name='outside' value='yes'>";
    let (session, navigations) = open(&page("https://example.test/dir/page", html, ""));
    eval(&session, "document.getElementById('form').submit()");
    assert_eq!(
        navigations.lock().unwrap()[0].0,
        "https://example.test/dir/search?a=1&c1=on&r=two&s=second&m=x&m=z\
         &t=line1%0D%0Aline2&outside=yes"
    );
}

#[test]
fn submitter_overrides_and_blank_targets_open_a_new_tab() {
    let html = "<form id='form' action='/default' method='get'>\
        <input name='q' value='v'>\
        <button id='other' formaction='/other' name='b' value='x'>Other</button>\
        <button id='blank' formtarget='_blank'>New</button>\
        <button id='post' formmethod='post'>Post</button></form>";
    let (session, navigations) = open(&page("https://example.test/", html, ""));
    session.dispatch_click_at(node(&session, "other")).unwrap();
    session.dispatch_click_at(node(&session, "blank")).unwrap();
    session.dispatch_click_at(node(&session, "post")).unwrap();
    assert_eq!(
        navigations.lock().unwrap().as_slice(),
        [
            (
                "https://example.test/other?q=v&b=x".to_owned(),
                NavigationBehavior::Auto
            ),
            (
                "https://example.test/default?q=v".to_owned(),
                NavigationBehavior::NewTab { background: false }
            ),
        ]
    );
}

#[test]
fn implicit_submission_without_a_button_needs_a_single_field() {
    let one = "<form action='/one'><input id='only' name='q'></form>";
    let (session, navigations) = open(&page("https://example.test/", one, ""));
    session.focus_at(Some(node(&session, "only"))).unwrap();
    session.type_text("a b").unwrap();
    press(&session, "Enter");
    assert_eq!(
        navigations.lock().unwrap()[0].0,
        "https://example.test/one?q=a+b"
    );

    let two = "<form action='/two'><input id='first' name='a'><input name='b'></form>";
    let (session, navigations) = open(&page("https://example.test/", two, ""));
    session.focus_at(Some(node(&session, "first"))).unwrap();
    press(&session, "Enter");
    assert!(navigations.lock().unwrap().is_empty());
}

#[test]
fn typing_fires_input_events_and_honors_before_input_and_keydown_cancellation() {
    let html = "<input id='field' maxlength='5'>";
    let script = "var log = ''; function add(entry) { log = log ? log + ' ' + entry : entry; } var field = document.getElementById('field'); \
        field.addEventListener('keydown', function (e) { add('keydown:' + e.key); \
            if (e.key === 'x') e.preventDefault(); }); \
        field.addEventListener('keypress', function (e) { add('keypress:' + e.key); }); \
        field.addEventListener('beforeinput', function (e) { add('beforeinput:' + e.inputType + ':' + e.data); \
            if (e.data === 'z') e.preventDefault(); }); \
        field.addEventListener('input', function (e) { add('input:' + field.value); }); \
        field.addEventListener('keyup', function (e) { add('keyup:' + e.key); });";
    let (session, _) = open(&page("https://example.test/", html, script));
    assert_eq!(
        session.focus_at(Some(node(&session, "field"))).unwrap(),
        Some(node(&session, "field"))
    );
    session.type_text("axz").unwrap();
    assert_eq!(
        eval(&session, "log"),
        Value::String(
            "keydown:a keypress:a beforeinput:insertText:a input:a keyup:a \
             keydown:x keyup:x \
             keydown:z keypress:z beforeinput:insertText:z keyup:z"
                .into()
        )
    );
    session.type_text("bcdefg").unwrap();
    assert_eq!(
        eval(&session, "field.value"),
        Value::String("abcde".into()),
        "maxlength caps typed text"
    );
}

#[test]
fn caret_movement_selection_and_deletion_edit_the_value() {
    let (session, _) = open(&page(
        "https://example.test/",
        "<input id='field' value='hello world'>",
        "",
    ));
    session.focus_at(Some(node(&session, "field"))).unwrap();
    let state = session.focused_text_control().unwrap();
    assert_eq!(state.selection, 11..11, "the caret starts at the end");
    press(&session, "Backspace");
    press(&session, "Home");
    press(&session, "Delete");
    let mut shift_right = KeyInput::new("ArrowRight");
    shift_right.modifiers.shift = true;
    session.press_key(&shift_right).unwrap();
    session.press_key(&shift_right).unwrap();
    assert_eq!(
        session.focused_text_control().unwrap().selected_text(),
        Some("el")
    );
    session.type_text("J").unwrap();
    assert_eq!(
        eval(&session, "document.getElementById('field').value"),
        Value::String("Jlo worl".into())
    );
    assert_eq!(
        eval(
            &session,
            "var f = document.getElementById('field'); f.selectionStart + ',' + f.selectionEnd"
        ),
        Value::String("1,1".into())
    );
    let mut select_all = KeyInput::new("a");
    if cfg!(target_os = "macos") {
        select_all.modifiers.meta = true;
    } else {
        select_all.modifiers.ctrl = true;
    }
    assert!(session.press_key(&select_all).unwrap().handled);
    assert_eq!(session.cut_selection().unwrap(), Some("Jlo worl".into()));
    session.insert_text("pasted\ntext").unwrap();
    assert_eq!(
        session.focused_text_control().unwrap().value,
        "pastedtext",
        "single-line controls drop pasted line breaks"
    );
    let rendered = session.rendering_document();
    let field = node(&session, "field");
    let html::NodeKind::Element(element) = rendered.get_node(field).unwrap().get_kind() else {
        panic!("field is an element");
    };
    assert_eq!(
        element
            .get_attribute("value".into())
            .map(|a| a.get_value().clone()),
        Some("pastedtext".into())
    );
}

#[test]
fn textarea_accepts_line_breaks_and_tab_moves_focus() {
    let html = "<input id='a'><textarea id='t'></textarea><button id='b'>B</button>\
                <a id='first' href='/x' tabindex='1'>x</a><div id='skip' tabindex='-1'></div>";
    let (session, _) = open(&page("https://example.test/", html, ""));
    press(&session, "Tab");
    assert_eq!(session.focused_element(), Some(node(&session, "first")));
    press(&session, "Tab");
    assert_eq!(session.focused_element(), Some(node(&session, "a")));
    press(&session, "Tab");
    assert_eq!(session.focused_element(), Some(node(&session, "t")));
    session.type_text("one\ntwo").unwrap();
    assert_eq!(
        eval(&session, "document.getElementById('t').value"),
        Value::String("one\ntwo".into())
    );
    let mut back = KeyInput::new("Tab");
    back.modifiers.shift = true;
    session.press_key(&back).unwrap();
    assert_eq!(session.focused_element(), Some(node(&session, "a")));
    // Clicking the background blurs the control.
    session.focus_at(None).unwrap();
    assert_eq!(session.focused_element(), None);
}

#[test]
fn change_fires_when_an_edited_control_loses_focus() {
    let html = "<input id='a'><input id='b'>";
    let script = "var changes = 0; document.getElementById('a').addEventListener('change', \
        function () { changes++; });";
    let (session, _) = open(&page("https://example.test/", html, script));
    session.focus_at(Some(node(&session, "a"))).unwrap();
    session.focus_at(Some(node(&session, "b"))).unwrap();
    assert_eq!(eval(&session, "changes"), Value::Number(0.0));
    session.focus_at(Some(node(&session, "a"))).unwrap();
    session.type_text("q").unwrap();
    session.focus_at(Some(node(&session, "b"))).unwrap();
    assert_eq!(eval(&session, "changes"), Value::Number(1.0));
}

#[test]
fn link_clicks_navigate_from_nested_content_and_modifiers_open_tabs() {
    let html = "<a id='link' href='/next'><span id='inner'>next</span></a>\
                <a id='blank' href='/blank' target='_blank'>blank</a>\
                <a id='canceled' href='/canceled'>canceled</a>";
    let script = "document.getElementById('canceled').addEventListener('click', \
        function (event) { event.preventDefault(); });";
    let (session, navigations) = open(&page("https://example.test/", html, script));
    session.dispatch_click_at(node(&session, "inner")).unwrap();
    session.dispatch_click_at(node(&session, "blank")).unwrap();
    session
        .dispatch_click_at(node(&session, "canceled"))
        .unwrap();
    let modifiers = KeyModifiers {
        meta: true,
        ..KeyModifiers::default()
    };
    session
        .dispatch_click_at_with_modifiers(node(&session, "link"), modifiers)
        .unwrap();
    assert_eq!(
        navigations.lock().unwrap().as_slice(),
        [
            (
                "https://example.test/next".to_owned(),
                NavigationBehavior::Auto
            ),
            (
                "https://example.test/blank".to_owned(),
                NavigationBehavior::NewTab { background: false }
            ),
            (
                "https://example.test/next".to_owned(),
                NavigationBehavior::NewTab { background: true }
            ),
        ]
    );
}

#[test]
fn enter_on_a_focused_link_follows_it_and_checkbox_clicks_toggle() {
    let html = "<a id='link' href='/go'>go</a><input type='checkbox' id='box'>";
    let script = "var changes = 0; document.getElementById('box').addEventListener('change', \
        function () { changes++; });";
    let (session, navigations) = open(&page("https://example.test/", html, script));
    session.focus_element(node(&session, "link")).unwrap();
    press(&session, "Enter");
    assert_eq!(navigations.lock().unwrap()[0].0, "https://example.test/go");
    session.dispatch_click_at(node(&session, "box")).unwrap();
    assert_eq!(
        eval(
            &session,
            "document.getElementById('box').checked + ':' + changes"
        ),
        Value::String("true:1".into())
    );
    eval(
        &session,
        "document.getElementById('box').addEventListener('click', function (e) { e.preventDefault(); });",
    );
    session.dispatch_click_at(node(&session, "box")).unwrap();
    assert_eq!(
        eval(
            &session,
            "document.getElementById('box').checked + ':' + changes"
        ),
        Value::String("true:1".into()),
        "a canceled click restores checkedness"
    );
}
