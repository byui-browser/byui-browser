//! Coverage for the request destination the page loader attaches to each
//! fetch: the page itself is a `document`, every subresource is not.

use std::{collections::HashMap, sync::Mutex};

use net::RequestDestination;

use super::*;

type Seen = Mutex<Vec<(String, RequestDestination)>>;

fn run(
    pages: &[(&str, &str)],
    address: &str,
) -> (Result<Page, LoadError>, Vec<(String, RequestDestination)>) {
    let pages: HashMap<_, _> = pages.iter().copied().collect();
    let seen: Seen = Mutex::new(Vec::new());
    let timeline = Mutex::new(Vec::new());
    let serve = |url: Url, destination: RequestDestination, integrity: Option<String>| {
        seen.lock().unwrap().push((url.to_string(), destination));
        assert!(integrity.is_none());
        let body = pages.get(url.as_str()).map(|body| (*body).to_owned());
        async move {
            match body {
                Some(body) => Ok(Fetched {
                    url,
                    body,
                    policy: None,
                    encoding: None,
                }),
                None => Err(LoadError::Status {
                    status: 404,
                    status_text: "Not Found".into(),
                }),
            }
        }
    };
    let result = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(load_page_with(
            address,
            &serve,
            |url, _| {
                let body = pages.get(url.as_str()).map(|body| body.as_bytes().to_vec());
                async move {
                    match body {
                        Some(body) => Ok(Fetched {
                            url,
                            body,
                            policy: None,
                            encoding: None,
                        }),
                        None => Err(LoadError::Status {
                            status: 404,
                            status_text: "Not Found".into(),
                        }),
                    }
                }
            },
            &timeline,
        ));
    (result, seen.into_inner().unwrap())
}

fn destination_of(seen: &[(String, RequestDestination)], url: &str) -> Option<RequestDestination> {
    seen.iter()
        .find(|(requested, _)| requested == url)
        .map(|(_, destination)| *destination)
}

#[test]
fn the_page_itself_is_requested_as_a_document() {
    let (result, seen) = run(
        &[("https://example.test/", "<p>hi</p>")],
        "https://example.test/",
    );
    assert!(result.is_ok());
    assert_eq!(
        seen,
        [(
            "https://example.test/".to_owned(),
            RequestDestination::Document
        )]
    );
}

#[test]
fn a_failing_document_is_still_requested_as_a_document() {
    let (result, seen) = run(&[], "https://example.test/missing");
    assert!(result.is_err());
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].1, RequestDestination::Document);
}

#[test]
fn stylesheets_scripts_and_imports_have_specific_destinations() {
    let (result, seen) = run(
        &[
            (
                "https://example.test/dir/",
                r#"<link rel="stylesheet" href="a.css"><script src="b.js"></script>"#,
            ),
            ("https://example.test/dir/a.css", "@import \"c.css\"; p{}"),
            ("https://example.test/dir/c.css", "div{}"),
            ("https://example.test/dir/b.js", "1"),
        ],
        "https://example.test/dir/",
    );
    result.expect("page loads");
    assert_eq!(
        destination_of(&seen, "https://example.test/dir/"),
        Some(RequestDestination::Document)
    );
    for (url, destination) in [
        ("https://example.test/dir/a.css", RequestDestination::Style),
        ("https://example.test/dir/b.js", RequestDestination::Script),
        ("https://example.test/dir/c.css", RequestDestination::Style),
    ] {
        assert_eq!(destination_of(&seen, url), Some(destination), "{url}");
    }
    let documents = seen
        .iter()
        .filter(|(_, destination)| *destination == RequestDestination::Document)
        .count();
    assert_eq!(documents, 1, "{seen:?}");
}

#[test]
fn failed_subresources_keep_specific_destinations() {
    let (result, seen) = run(
        &[(
            "https://example.test/",
            r#"<link rel="stylesheet" href="gone.css"><script src="gone.js"></script>"#,
        )],
        "https://example.test/",
    );
    result.expect("page loads despite missing subresources");
    assert_eq!(
        destination_of(&seen, "https://example.test/gone.css"),
        Some(RequestDestination::Style)
    );
    assert_eq!(
        destination_of(&seen, "https://example.test/gone.js"),
        Some(RequestDestination::Script)
    );
}

#[test]
fn an_invalid_address_makes_no_request() {
    let (result, seen) = run(&[], "   ");
    assert!(result.is_err());
    assert!(seen.is_empty());
}

#[test]
fn schemeless_addresses_are_normalized_before_the_document_request() {
    let (result, seen) = run(&[("https://example.test/", "<p>x</p>")], "  example.test  ");
    result.expect("page loads");
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, "https://example.test/");
    assert_eq!(seen[0].1, RequestDestination::Document);
}

#[test]
fn main_resource_requests_are_document_navigations_and_others_are_not() {
    let document = Url::parse("https://example.test/page").unwrap();
    let main = resource_request(&document, None, true);
    assert!(main.is_document_navigation());
    let script = resource_request(
        &Url::parse("https://example.test/app.js").unwrap(),
        Some(&document),
        false,
    );
    assert!(!script.is_document_navigation());
    let cross = resource_request(
        &Url::parse("https://cdn.test/app.js").unwrap(),
        Some(&document),
        false,
    );
    assert!(!cross.is_document_navigation());
}
