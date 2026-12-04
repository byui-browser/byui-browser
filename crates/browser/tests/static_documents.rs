//! End-to-end runtime and request boundaries for static local documents.

use std::sync::{Arc, Mutex};

use browser::{BrowserRuntime, Page, PageResources};
use net::{FetchEnvironment, Request, RequestDestination, Url};
use webapis::{AlertSink, ConsoleSink};

#[derive(Default)]
struct Output(Mutex<Vec<String>>);
impl ConsoleSink for Output {
    fn log(&self, message: &str) {
        self.0.lock().unwrap().push(message.to_owned());
    }
}
impl AlertSink for Output {
    fn alert(&self, message: &str) {
        self.0.lock().unwrap().push(message.to_owned());
    }
}

#[test]
fn raw_local_pages_cannot_execute_scripts_handlers_or_navigation() {
    let runtime = BrowserRuntime::in_memory();
    let output = Arc::new(Output::default());
    let navigations = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&navigations);
    let page = Page {
        url: "file:///selected/document.html".into(),
        html: "<meta http-equiv=refresh content='0;url=https://outside.test'>\
               <base href='https://outside.test/'>\
               <iframe src='https://outside.test/'></iframe>\
               <object data='https://outside.test/'></object>\
               <svg><a href='https://outside.test/'>svg link</a></svg>\
               <a id=link href='https://outside.test/' onclick='print()'>text</a>\
               <form action='https://outside.test/'><button formaction='https://outside.test/'>submit</button></form>\
               <script>print();location.href='https://outside.test/';</script>".into(),
        scripts: vec!["print();location.href='https://outside.test/';".into()],
        stylesheets: Vec::new(),
        resources: PageResources::default(),
    };
    let session = runtime
        .open_page_with_navigation(
            &page,
            output.clone(),
            output.clone(),
            runtime.request_controller(None),
            runtime.security_context_for_url(&page.url),
            Arc::new(move |url, _| observed.lock().unwrap().push(url)),
        )
        .unwrap();
    assert!(output.0.lock().unwrap().is_empty());
    assert!(session.evaluate_script("print()").is_err());
    let html = session.document_html();
    assert!(html.contains("text"));
    for forbidden in [
        "<script",
        "onclick",
        "href=",
        "action=",
        "formaction=",
        "<meta",
        "<iframe",
        "<object",
        "<svg",
    ] {
        assert!(!html.contains(forbidden), "retained {forbidden}: {html}");
    }
    assert!(navigations.lock().unwrap().is_empty());
}

#[test]
fn local_request_policy_denies_http_and_https_before_transport_without_explicit_policy() {
    let runtime = BrowserRuntime::in_memory();
    let controller = runtime.request_controller(None);
    let executor = tokio::runtime::Runtime::new().unwrap();
    for destination in [
        RequestDestination::Empty,
        RequestDestination::Script,
        RequestDestination::Style,
        RequestDestination::Image,
        RequestDestination::Font,
        RequestDestination::Document,
    ] {
        for target in ["http://127.0.0.1:9/leak", "https://127.0.0.1:9/leak"] {
            let mut request = Request::get(target);
            request.set_environment(FetchEnvironment {
                base_url: Some(Url::parse("file:///selected/document.html").unwrap()),
                ..FetchEnvironment::default()
            });
            request.set_destination(destination);
            assert!(
                matches!(
                    executor.block_on(controller.fetch(request)),
                    Err(net::RequestError::UnsupportedFeature(
                        "document security policy"
                    ))
                ),
                "{target} {destination:?}"
            );
        }
    }
}
