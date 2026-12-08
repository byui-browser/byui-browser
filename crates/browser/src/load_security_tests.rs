//! Loader-side static local document regression.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn local_html_never_discovers_or_downloads_active_or_network_resources() {
    let calls = AtomicUsize::new(0);
    let timeline = Mutex::new(Vec::new());
    let page = tokio::runtime::Runtime::new().unwrap().block_on(load_page_with(
        "file:///selected/document.html",
        |url, destination, integrity| {
            calls.fetch_add(1, Ordering::SeqCst);
            assert_eq!(destination, RequestDestination::Document);
            assert!(integrity.is_none());
            async move { Ok(Fetched {
                policy: Some(crate::document_policy::policy_from_headers(&url, &net::Headers::new())),
                encoding: None,
                url,
                body: "<h1>local text</h1><style>@import 'https://outside.test/a.css';</style>\
                    <link rel=stylesheet href=https://outside.test/style.css>\
                    <img src=https://outside.test/image.png>\
                    <script src=https://outside.test/script.js></script>\
                    <script>fetch('https://outside.test/leak')</script>".into(),
            }) }
        },
        |_, _| async { panic!("static local document requested a binary resource") },
        &timeline,
    )).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(page.scripts.is_empty());
    assert!(page.stylesheets.is_empty());
    assert!(page.resources.images.is_empty());
    assert!(page.resources.fonts.is_empty());
    assert!(page.html.contains("local text"));
    assert!(!page.html.contains("<script"));
    assert!(!page.html.contains("src="));
}

/// Loads `body` as `https://app.test/` under the CSP `csp`, serving other
/// URLs from `subresources`, and returns the page and every requested URL.
fn load_with_csp(body: &str, csp: &str, subresources: &[(&str, &str)]) -> (Page, Vec<String>) {
    let requested = Mutex::new(Vec::new());
    let timeline = Mutex::new(Vec::new());
    let page = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(load_page_with(
            "https://app.test/",
            |url: Url, destination, _integrity| {
                requested.lock().unwrap().push(url.to_string());
                let body = if destination == RequestDestination::Document {
                    Some(body.to_owned())
                } else {
                    subresources
                        .iter()
                        .find(|(path, _)| *path == url.as_str())
                        .map(|(_, source)| (*source).to_owned())
                };
                let mut headers = net::Headers::new();
                headers.append_str("content-security-policy", csp).unwrap();
                let policy = (destination == RequestDestination::Document)
                    .then(|| crate::document_policy::policy_from_headers(&url, &headers));
                async move {
                    body.map(|body| Fetched {
                        url,
                        body,
                        policy,
                        encoding: None,
                    })
                    .ok_or(LoadError::Status {
                        status: 404,
                        status_text: "Not Found".into(),
                    })
                }
            },
            |_, _| async {
                Err(LoadError::Status {
                    status: 404,
                    status_text: "Not Found".into(),
                })
            },
            &timeline,
        ))
        .unwrap();
    (page, requested.into_inner().unwrap())
}

#[test]
fn nonce_and_strict_dynamic_policies_run_only_nonced_parser_scripts() {
    let (page, requested) = load_with_csp(
        "<script nonce=n1>good()</script><script>bad()</script>\
         <script nonce=n1 src=/a.js></script><script src=/b.js></script>\
         <script nonce=wrong>alsoBad()</script>",
        "object-src 'none';base-uri 'self';script-src 'nonce-n1' 'strict-dynamic' \
         'report-sample' 'unsafe-eval' 'unsafe-inline' https: http:;report-uri /csp",
        &[
            ("https://app.test/a.js", "a()"),
            ("https://app.test/b.js", "b()"),
        ],
    );
    assert_eq!(page.scripts, ["good()", "", "a()", "", ""]);
    assert!(requested.contains(&"https://app.test/a.js".to_owned()));
    assert!(!requested.contains(&"https://app.test/b.js".to_owned()));
}

#[test]
fn base_uri_drops_a_disallowed_parser_inserted_base_href() {
    let (page, _) = load_with_csp(
        "<head><base href=\"https://evil.test/\"></head><p>text</p>",
        "base-uri 'self'",
        &[],
    );
    assert!(!page.html.contains("evil.test"));
    let (page, _) = load_with_csp(
        "<head><base href=\"/docs/\"></head><p>text</p>",
        "base-uri 'self'",
        &[],
    );
    assert!(page.html.contains("href=\"/docs/\""), "{}", page.html);
}
