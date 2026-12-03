//! Public-contract tests for `security`.
//!
//! Run ignored tests with `cargo test -p security -- --ignored` to see the backlog.

use security::{Cookie, CookieJar, Origin, SecurityError, same_origin};

mod support;

use support::primary_origin;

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
    let https = primary_origin();
    let http = Origin::with_port("http", https.host(), 80);
    let mut jar = CookieJar::new();
    jar.store(
        &https,
        Cookie {
            name: "session".into(),
            value: "abc".into(),
            domain: https.host().into(),
            secure: true,
        },
    );
    assert_eq!(jar.cookies_for(&https).len(), 1);
    assert!(jar.cookies_for(&http).is_empty());
}
