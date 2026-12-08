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
