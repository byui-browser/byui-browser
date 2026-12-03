//! Public-contract tests for `security`.
//!
//! Run ignored tests with `cargo test -p security -- --ignored` to see the backlog.

use security::{CookieAccess, CookieJar, CookieRequest, Origin, same_origin};
use std::time::SystemTime;
use url::Url;

mod support;

#[test]
#[ignore = "TODO(security): origin parsing not implemented"]
fn parses_origin_with_default_port() {
    let origin = Origin::parse("https://byui.instructure.com/courses/1").expect("origin");
    assert_eq!(origin.scheme(), "https");
    assert_eq!(origin.host(), "byui.instructure.com");
    assert_eq!(origin.port(), 443);
}

#[test]
#[ignore = "TODO(security): origin parsing not implemented"]
fn path_does_not_affect_origin() {
    let a = Origin::parse("https://example.test/a").expect("origin");
    let b = Origin::parse("https://example.test/b").expect("origin");
    assert!(same_origin(&a, &b));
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
