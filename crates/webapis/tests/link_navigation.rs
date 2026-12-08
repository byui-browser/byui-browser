use std::sync::{Arc, Mutex};

use html::{NodeID, parse_raw_html};
use js::{Realm, Value};
use net::Url;
use webapis::{
    Document, LocationNavigate, NavigationBehavior, dispatch_click_at_live,
    register_location_with_navigation, register_shared_document_with_location,
};

type NavigationLog = Arc<Mutex<Vec<(Url, NavigationBehavior)>>>;

fn setup(markup: &str) -> (Realm, Arc<Mutex<Document>>, NavigationLog) {
    let mut realm = Realm::new();
    let navigations = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&navigations);
    let navigate: LocationNavigate = Arc::new(move |url, behavior| {
        recorded.lock().unwrap().push((url, behavior));
    });
    register_location_with_navigation(
        &mut realm,
        Url::parse("https://example.test/current/page.html").unwrap(),
        navigate,
    )
    .unwrap();
    let location = match realm.registered_global_value("location").unwrap() {
        Value::Object(location) => location,
        value => panic!("unexpected location: {value:?}"),
    };
    let document = Arc::new(Mutex::new(Document::from_html_document(&parse_raw_html(
        markup.into(),
    ))));
    register_shared_document_with_location(&mut realm, Arc::clone(&document), location).unwrap();
    (realm, document, navigations)
}

fn node(document: &Arc<Mutex<Document>>, id: &str) -> NodeID {
    document.lock().unwrap().get_element_by_id(id).unwrap().node
}

#[test]
fn anchor_href_resolves_and_click_uses_location_navigation() {
    let (realm, document, navigations) =
        setup("<base href='/docs/'><a id='link' href='next.html'>next</a>");
    assert_eq!(
        realm.evaluate_script(
            "document.getElementById('link').href === 'https://example.test/docs/next.html'",
        ),
        Ok(Value::Boolean(true))
    );

    assert_eq!(
        dispatch_click_at_live(&document, node(&document, "link")),
        Ok(Value::Boolean(true))
    );
    let navigations = navigations.lock().unwrap();
    assert_eq!(navigations.len(), 1);
    assert_eq!(
        navigations[0].0.as_str(),
        "https://example.test/docs/next.html"
    );
    assert_eq!(navigations[0].1, NavigationBehavior::Auto);
}

#[test]
fn canceled_or_new_context_anchor_click_does_not_navigate() {
    let (realm, document, navigations) = setup(
        "<a id='canceled' href='/canceled'>canceled</a><a id='new' href='/new' target='_blank'>new</a>",
    );
    assert_eq!(
        realm.evaluate_script(
            "document.getElementById('canceled').addEventListener('click', event => event.preventDefault()); true",
        ),
        Ok(Value::Boolean(true))
    );
    assert_eq!(
        dispatch_click_at_live(&document, node(&document, "canceled")),
        Ok(Value::Boolean(false))
    );
    assert_eq!(
        dispatch_click_at_live(&document, node(&document, "new")),
        Ok(Value::Boolean(true))
    );
    assert!(navigations.lock().unwrap().is_empty());
}

#[test]
fn anchor_href_setter_mutates_the_content_attribute() {
    let (realm, _document, _navigations) = setup("<a id='link'></a>");
    assert_eq!(
        realm.evaluate_script(
            "var link = document.getElementById('link'); link.href = '/updated'; link.getAttribute('href') === '/updated' && link.href === 'https://example.test/updated'",
        ),
        Ok(Value::Boolean(true))
    );
}

#[test]
fn invalid_href_is_empty_and_live_target_is_used_after_dispatch() {
    let (realm, document, navigations) =
        setup("<a id='invalid' href='http://['></a><a id='link' href='/next' target='_self'></a>");
    assert_eq!(
        realm.evaluate_script("document.getElementById('invalid').href"),
        Ok(Value::String(String::new()))
    );

    assert_eq!(
        realm.evaluate_script(
            "document.getElementById('link').addEventListener('click', () => document.getElementById('link').setAttribute('target', '_blank')); true",
        ),
        Ok(Value::Boolean(true))
    );
    assert_eq!(
        dispatch_click_at_live(&document, node(&document, "link")),
        Ok(Value::Boolean(true))
    );
    assert!(navigations.lock().unwrap().is_empty());
}

#[test]
fn top_and_parent_targets_use_the_single_browsing_context() {
    for target in ["_top", "_parent"] {
        let (realm, document, navigations) =
            setup(&format!("<a id='link' href='/next' target='{target}'></a>"));
        assert_eq!(
            dispatch_click_at_live(&document, node(&document, "link")),
            Ok(Value::Boolean(true))
        );
        assert_eq!(
            navigations.lock().unwrap()[0].0.as_str(),
            "https://example.test/next",
            "target {target}"
        );
        let _ = realm;
    }
}

#[test]
fn javascript_urls_execute_in_the_page_realm_without_navigation() {
    let (realm, document, navigations) =
        setup("<a id='link' href='javascript:window.linkRan = true'></a>");
    assert_eq!(
        dispatch_click_at_live(&document, node(&document, "link")),
        Ok(Value::Boolean(true))
    );
    assert_eq!(
        realm.evaluate_script("window.linkRan === true"),
        Ok(Value::Boolean(true))
    );
    assert!(navigations.lock().unwrap().is_empty());
}

#[test]
fn area_elements_follow_links_when_parsed() {
    let (realm, document, navigations) =
        setup("<map name='map'><area id='link' href='/area'></map>");
    assert_eq!(
        realm.evaluate_script("document.getElementById('link').href"),
        Ok(Value::String("https://example.test/area".into()))
    );
    assert_eq!(
        dispatch_click_at_live(&document, node(&document, "link")),
        Ok(Value::Boolean(true))
    );
    assert_eq!(
        navigations.lock().unwrap()[0].0.as_str(),
        "https://example.test/area"
    );
}
