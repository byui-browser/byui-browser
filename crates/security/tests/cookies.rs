//! Regression coverage for the supported, conservative cookie policy.
use security::{CookieAccess, CookieError, CookieJar, CookieRequest, SameSite};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use url::Url;

fn now() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}
fn context(url: &Url) -> CookieRequest<'_> {
    CookieRequest {
        url,
        site_for_cookies: Some(url),
        redirect_chain: &[],
        top_level_navigation: false,
        safe_method: true,
        access: CookieAccess::Http,
    }
}
fn url(path: &str) -> Url {
    Url::parse(path).unwrap()
}

#[test]
fn cookie_scope_uses_host_domain_path_and_order_not_port() {
    let source = url("https://www.example.com/account/login");
    let mut jar = CookieJar::new();
    jar.store_set_cookie(&context(&source), "host=one", now())
        .unwrap();
    jar.store_set_cookie(
        &context(&source),
        "domain=two; Domain=.example.com; Path=/",
        now(),
    )
    .unwrap();
    jar.store_set_cookie(&context(&source), "specific=three; Path=/account", now())
        .unwrap();
    assert_eq!(
        jar.header_for_request(&context(&source), now()).as_deref(),
        Some("host=one; specific=three; domain=two")
    );
    let sub = url("https://sub.example.com/account");
    assert_eq!(
        jar.header_for_request(&context(&sub), now()).as_deref(),
        Some("domain=two")
    );
    let sibling_path = url("https://www.example.com/accounting");
    assert_eq!(
        jar.header_for_request(&context(&sibling_path), now())
            .as_deref(),
        Some("domain=two")
    );
    let other_port = url("https://www.example.com:8443/account");
    assert_eq!(
        jar.cookies_for_request(&context(&other_port), now()).len(),
        3
    );
    let cookies = jar.cookies_for_request(&context(&source), now());
    assert_eq!(cookies[0].path(), "/account");
    assert!(cookies[0].host_only());
    assert_eq!(cookies[0].name(), "host");
    assert_eq!(cookies[0].value(), "one");
    assert_eq!(cookies[0].domain(), "www.example.com");
    assert_eq!(cookies[0].same_site(), SameSite::Lax);
}

#[test]
fn unrelated_public_suffix_and_ip_suffix_domains_are_rejected() {
    let source = url("https://app.example.co.uk/");
    let mut jar = CookieJar::new();
    for cookie in [
        "sid=bad; Domain=evil.test",
        "sid=bad; Domain=co.uk",
        "sid=bad; Domain=example.co.uk.",
        "sid=bad; Domain=..example.co.uk",
    ] {
        assert_eq!(
            jar.store_set_cookie(&context(&source), cookie, now()),
            Err(CookieError::Domain),
            "{cookie}"
        );
    }
    let ip = url("https://127.0.0.1/");
    assert_eq!(
        jar.store_set_cookie(&context(&ip), "sid=bad; Domain=0.0.1", now()),
        Err(CookieError::Domain)
    );
    assert_eq!(jar.header_for_request(&context(&source), now()), None);
}

#[test]
fn replacement_deletion_and_expiry_respect_the_cookie_key() {
    let source = url("https://example.com/a/page");
    let mut jar = CookieJar::new();
    jar.store_set_cookie(&context(&source), "sid=root; Path=/", now())
        .unwrap();
    jar.store_set_cookie(&context(&source), "sid=path; Path=/a; Max-Age=10", now())
        .unwrap();
    jar.store_set_cookie(&context(&source), "sid=replaced; Path=/", now())
        .unwrap();
    assert_eq!(
        jar.header_for_request(&context(&source), now()).as_deref(),
        Some("sid=path; sid=replaced")
    );
    assert_eq!(
        jar.header_for_request(&context(&source), now() + Duration::from_secs(10))
            .as_deref(),
        Some("sid=replaced")
    );
    jar.store_set_cookie(&context(&source), "sid=delete; Path=/a; Max-Age=0", now())
        .unwrap();
    assert_eq!(
        jar.header_for_request(&context(&source), now()).as_deref(),
        Some("sid=replaced")
    );
    jar.store_set_cookie(&context(&source), "sid=delete; Path=/; Max-Age=-1", now())
        .unwrap();
    assert_eq!(jar.header_for_request(&context(&source), now()), None);
}

#[test]
fn max_age_overrides_expires_and_lifetimes_are_capped() {
    let source = url("https://example.com/");
    let mut jar = CookieJar::new();
    jar.store_set_cookie(
        &context(&source),
        "sid=live; Expires=Wed, 09 Jun 2021 10:18:14 GMT; Max-Age=10",
        now(),
    )
    .unwrap();
    assert!(jar.header_for_request(&context(&source), now()).is_some());
    assert!(
        jar.header_for_request(&context(&source), now() + Duration::from_secs(10))
            .is_none()
    );
    jar.store_set_cookie(
        &context(&source),
        "sid=gone; Expires=Wed, 09 Jun 2021 10:18:14 GMT",
        now(),
    )
    .unwrap();
    assert!(jar.header_for_request(&context(&source), now()).is_none());
    jar.store_set_cookie(
        &context(&source),
        "long=one; Max-Age=9999999999999999999999999999999",
        now(),
    )
    .unwrap();
    let cookies = jar.cookies_for_request(&context(&source), now());
    assert_eq!(
        cookies[0].expires_at(),
        Some(now() + Duration::from_secs(400 * 24 * 60 * 60))
    );
}

#[test]
fn samesite_strict_lax_none_and_redirects_are_enforced() {
    let source = url("https://account.example.com/");
    let external = url("https://other.test/");
    let mut jar = CookieJar::new();
    for cookie in [
        "strict=one; SameSite=Strict",
        "lax=two",
        "none=three; SameSite=None; Secure",
    ] {
        jar.store_set_cookie(&context(&source), cookie, now())
            .unwrap();
    }
    let mut request = context(&source);
    request.site_for_cookies = Some(&external);
    assert_eq!(
        jar.header_for_request(&request, now()).as_deref(),
        Some("none=three")
    );
    request.top_level_navigation = true;
    assert_eq!(
        jar.header_for_request(&request, now()).as_deref(),
        Some("lax=two; none=three")
    );
    request.safe_method = false;
    assert_eq!(
        jar.header_for_request(&request, now()).as_deref(),
        Some("none=three")
    );
    request.site_for_cookies = Some(&source);
    request.top_level_navigation = false;
    let chain = [source.clone(), external.clone(), source.clone()];
    request.redirect_chain = &chain;
    assert_eq!(
        jar.header_for_request(&request, now()).as_deref(),
        Some("none=three")
    );
    request.redirect_chain = &[];
    let same_site = url("https://other.example.com:8443/");
    request.site_for_cookies = Some(&same_site);
    assert_eq!(jar.cookies_for_request(&request, now()).len(), 3);
    let insecure_site = url("http://account.example.com/");
    request.site_for_cookies = Some(&insecure_site);
    assert_eq!(
        jar.header_for_request(&request, now()).as_deref(),
        Some("none=three")
    );
}

#[test]
fn cross_site_subresources_cannot_set_lax_or_strict_cookies() {
    let source = url("https://example.com/");
    let external = url("https://external.test/");
    let mut request = context(&source);
    request.site_for_cookies = Some(&external);
    let mut jar = CookieJar::new();
    assert_eq!(
        jar.store_set_cookie(&request, "sid=one", now()),
        Err(CookieError::CrossSite)
    );
    assert_eq!(
        jar.store_set_cookie(&request, "sid=one; SameSite=Strict", now()),
        Err(CookieError::CrossSite)
    );
    jar.store_set_cookie(&request, "sid=one; SameSite=None; Secure", now())
        .unwrap();
    request.top_level_navigation = true;
    jar.store_set_cookie(&request, "nav=one; SameSite=Strict", now())
        .unwrap();
}

#[test]
fn secure_cookies_cannot_be_set_over_http_or_overwritten_by_http() {
    let https = url("https://example.com/login");
    let http = url("http://example.com/login/child");
    let mut jar = CookieJar::new();
    jar.store_set_cookie(&context(&https), "sid=secret; Secure; Path=/login", now())
        .unwrap();
    for cookie in [
        "sid=bad; Secure",
        "sid=bad; Path=/login",
        "sid=; Path=/login; Max-Age=0",
        "sid=bad; Path=/login/child",
    ] {
        assert_eq!(
            jar.store_set_cookie(&context(&http), cookie, now()),
            Err(CookieError::Insecure)
        );
    }
    assert_eq!(jar.header_for_request(&context(&http), now()), None);
    assert_eq!(
        jar.header_for_request(&context(&https), now()).as_deref(),
        Some("sid=secret")
    );
    assert_eq!(
        jar.store_set_cookie(&context(&https), "bad=one; SameSite=None", now()),
        Err(CookieError::Insecure)
    );
}

#[test]
fn httponly_is_sent_over_http_api_and_hidden_and_protected_from_script_apis() {
    let source = url("https://example.com/");
    let mut jar = CookieJar::new();
    jar.store_set_cookie(&context(&source), "sid=secret; HttpOnly; Secure", now())
        .unwrap();
    assert!(jar.cookies_for_request(&context(&source), now())[0].http_only());
    let mut script = context(&source);
    script.access = CookieAccess::Script;
    assert_eq!(jar.header_for_request(&script, now()), None);
    for cookie in ["sid=changed", "sid=; Max-Age=0", "other=one; HttpOnly"] {
        assert_eq!(
            jar.store_set_cookie(&script, cookie, now()),
            Err(CookieError::HttpOnly)
        );
    }
    assert_eq!(
        jar.header_for_request(&context(&source), now()).as_deref(),
        Some("sid=secret")
    );
}

#[test]
fn prefixes_and_partitioned_cookies_fail_closed() {
    let source = url("https://example.com/");
    let mut jar = CookieJar::new();
    for cookie in [
        "__Secure-id=bad",
        "__sEcUrE-id=bad",
        "__Host-id=bad; Secure",
        "__Host-id=bad; Secure; Path=/; Domain=example.com",
        "__Host-id=bad; Secure; Path=/other",
    ] {
        assert_eq!(
            jar.store_set_cookie(&context(&source), cookie, now()),
            Err(CookieError::Prefix),
            "{cookie}"
        );
    }
    jar.store_set_cookie(&context(&source), "__Host-id=good; Secure; Path=/", now())
        .unwrap();
    assert_eq!(
        jar.store_set_cookie(&context(&source), "id=one; Secure; Partitioned", now()),
        Err(CookieError::UnsupportedPartition)
    );
}

#[test]
fn malformed_and_oversized_values_do_not_corrupt_existing_cookies() {
    let source = url("https://example.com/");
    let mut jar = CookieJar::new();
    jar.store_set_cookie(&context(&source), "sid=good", now())
        .unwrap();
    for cookie in [
        "",
        "missing",
        "=empty",
        "bad name=one",
        "sid=line\r\nbreak",
        "sid=comma,value",
        "sid=back\\slash",
    ] {
        assert_eq!(
            jar.store_set_cookie(&context(&source), cookie, now()),
            Err(CookieError::Invalid),
            "{cookie:?}"
        );
    }
    assert_eq!(
        jar.store_set_cookie(
            &context(&source),
            &format!("large={}", "a".repeat(4096)),
            now()
        ),
        Err(CookieError::Invalid)
    );
    assert_eq!(
        jar.header_for_request(&context(&source), now()).as_deref(),
        Some("sid=good")
    );
    let data = url("data:text/plain,hello");
    assert_eq!(
        jar.store_set_cookie(&context(&data), "sid=one", now()),
        Err(CookieError::Invalid)
    );
}

#[test]
fn site_capacity_is_bounded_and_eviction_keeps_secure_cookies_first() {
    let source = url("https://example.com/");
    let mut jar = CookieJar::new();
    jar.store_set_cookie(&context(&source), "secure=keep; Secure", now())
        .unwrap();
    for index in 0..180 {
        jar.store_set_cookie(&context(&source), &format!("n{index}=one"), now())
            .unwrap();
    }
    let cookies = jar.cookies_for_request(&context(&source), now());
    assert_eq!(cookies.len(), 180);
    assert!(cookies.iter().any(|c| c.name() == "secure"));
    assert!(!cookies.iter().any(|c| c.name() == "n0"));
}

#[test]
fn schemeful_sites_keep_ip_addresses_and_private_suffix_tenants_separate() {
    use security::cookies::same_site;
    assert!(!same_site(
        &url("http://127.0.0.1/"),
        &url("http://10.0.0.1/")
    ));
    assert!(same_site(
        &url("http://127.0.0.1:8000/"),
        &url("http://127.0.0.1:9000/")
    ));
    assert!(!same_site(
        &url("https://alice.github.io/"),
        &url("https://bob.github.io/")
    ));
    assert!(!same_site(&url("https://[::1]/"), &url("https://[::2]/")));
    assert!(!same_site(
        &url("data:text/plain,hi"),
        &url("data:text/plain,hi")
    ));
}

#[test]
fn duplicate_attributes_and_replacement_preserve_creation_order() {
    let source = url("https://example.com/");
    let mut jar = CookieJar::new();
    jar.store_set_cookie(&context(&source), "first=one; Path=/", now())
        .unwrap();
    jar.store_set_cookie(&context(&source), "second=two; Path=/", now())
        .unwrap();
    jar.store_set_cookie(
        &context(&source),
        "first=changed; Path=/ignored; Path=/; Max-Age=0; Max-Age=10",
        now(),
    )
    .unwrap();
    assert_eq!(
        jar.header_for_request(&context(&source), now()).as_deref(),
        Some("first=changed; second=two")
    );
    jar.store_set_cookie(
        &context(&source),
        "first=domain; Domain=example.com; Path=/",
        now(),
    )
    .unwrap();
    assert_eq!(jar.cookies_for_request(&context(&source), now()).len(), 3);
    jar.store_set_cookie(
        &context(&source),
        "first=; Domain=example.com; Path=/; Max-Age=0",
        now(),
    )
    .unwrap();
    assert_eq!(
        jar.header_for_request(&context(&source), now()).as_deref(),
        Some("first=changed; second=two")
    );
}
