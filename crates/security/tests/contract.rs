//! Public-contract tests for `security`.
//!
//! Run ignored tests with `cargo test -p security -- --ignored` to see the backlog.

use security::{CookieAccess, CookieJar, CookieRequest, Origin, SecurityError, same_origin};
use std::time::SystemTime;
use url::Url;

mod support;

#[test]
fn parses_origin_with_default_port() {
    let origin = Origin::parse("https://byui.instructure.com/courses/1").expect("origin");
    assert_eq!(origin.scheme(), "https");
    assert_eq!(origin.host(), "byui.instructure.com");
    assert_eq!(origin.port(), 443);
}

#[test]
fn path_does_not_affect_origin() {
    let a = Origin::parse("https://example.test/a").expect("origin");
    let b = Origin::parse("https://example.test/b").expect("origin");
    assert!(same_origin(&a, &b));
}

#[test]
fn parses_non_default_port_and_normalizes_tuple_fields() {
    let origin = Origin::parse("HTTPS://EXAMPLE.TEST:8443/path?query#fragment").expect("origin");

    assert_eq!(origin.scheme(), "https");
    assert_eq!(origin.host(), "example.test");
    assert_eq!(origin.port(), 8443);
}

#[test]
fn rejects_invalid_and_opaque_urls_without_panicking() {
    for value in [
        "",
        "not a URL",
        "https:///missing-host",
        "file:///tmp/page",
        "data:text/html,hello",
        "ftp://example.test/",
    ] {
        assert!(matches!(
            Origin::parse(value),
            Err(SecurityError::InvalidOrigin(actual)) if actual == value
        ));
    }
}

#[test]
fn secure_cookie_is_not_sent_over_http() {
    let https = Url::parse("https://site.test/").unwrap();
    let http = Url::parse("http://site.test/").unwrap();
    let request = |url| CookieRequest {
        url,
        site_for_cookies: Some(&https),
        redirect_chain: &[],
        top_level_navigation: false,
        safe_method: true,
        access: CookieAccess::Http,
    };
    let mut jar = CookieJar::new();
    let now = SystemTime::now();
    jar.store_set_cookie(&request(&https), "session=abc; Secure", now)
        .unwrap();
    assert_eq!(jar.cookies_for_request(&request(&https), now).len(), 1);
    assert!(jar.cookies_for_request(&request(&http), now).is_empty());
}
