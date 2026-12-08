//! URL origin normalization and opaque identity regression tests.

use std::collections::HashSet;

use security::{
    Origin, RendererSecurityContext, SecurityError, StorageKey, StoragePermission,
    permissions::{PermissionKind, PermissionPolicy, PermissionState},
    same_origin,
};

#[test]
fn url_components_outside_the_origin_do_not_change_identity() {
    let first = Origin::parse("HTTPS://user:password@EXAMPLE.COM:443/a?query#fragment").unwrap();
    let second = Origin::parse("https://example.com/b").unwrap();
    assert!(same_origin(&first, &second));
    assert_eq!(first.ascii_serialization(), "https://example.com");
    assert_eq!(first, Origin::new("HTTPS", "EXAMPLE.COM", None));
}

#[test]
fn http_origins_use_networking_compatible_tuple_identity() {
    let serialized = Origin::parse("HTTPS://EXAMPLE.test/path?query#fragment").unwrap();
    let explicit_default = Origin::parse("https://example.test:443/other").unwrap();
    let non_default = Origin::parse("https://example.test:8443/other").unwrap();

    assert_eq!(serialized.scheme(), "https");
    assert_eq!(serialized.host(), "example.test");
    assert_eq!(serialized.effective_port(), Some(443));
    assert!(same_origin(&serialized, &explicit_default));
    assert!(!same_origin(&serialized, &non_default));
}

#[test]
fn credentials_do_not_create_a_second_http_origin() {
    let with_credentials = Origin::parse("https://user:secret@example.test/account").unwrap();
    let without_credentials = Origin::parse("https://example.test/settings").unwrap();

    assert!(same_origin(&with_credentials, &without_credentials));
    assert_eq!(
        with_credentials.ascii_serialization(),
        "https://example.test"
    );
}

#[test]
fn default_ports_are_normalized_and_nondefault_ports_are_preserved() {
    for (scheme, default_port) in [
        ("http", 80),
        ("https", 443),
        ("ws", 80),
        ("wss", 443),
        ("ftp", 21),
    ] {
        let implicit = Origin::parse(&format!("{scheme}://example.com/path")).unwrap();
        let explicit = Origin::parse(&format!("{scheme}://example.com:{default_port}/")).unwrap();
        assert_eq!(implicit, explicit);
        assert_eq!(implicit.port(), default_port);
        assert_eq!(
            implicit.ascii_serialization(),
            format!("{scheme}://example.com")
        );
        assert_eq!(implicit, Origin::new(scheme, "example.com", None));
        let nondefault = Origin::parse(&format!("{scheme}://example.com:8443/")).unwrap();
        assert_ne!(implicit, nondefault);
        assert_eq!(
            nondefault.ascii_serialization(),
            format!("{scheme}://example.com:8443")
        );
        let zero = Origin::parse(&format!("{scheme}://example.com:0/")).unwrap();
        assert_ne!(implicit, zero);
        assert_eq!(
            zero.ascii_serialization(),
            format!("{scheme}://example.com:0")
        );
    }
}

#[test]
fn unicode_domains_and_ip_addresses_use_url_normalization() {
    let unicode = Origin::parse("https://BÜCHER.example/").unwrap();
    assert_eq!(unicode.host(), "xn--bcher-kva.example");
    assert_eq!(unicode, Origin::new("https", "bücher.example", None));
    assert_eq!(Origin::parse("http://127.1/").unwrap().host(), "127.0.0.1");
    let ipv6 = Origin::parse("https://[2001:0DB8:0:0:0:0:0:1]:8443/path").unwrap();
    assert_eq!(ipv6.host(), "[2001:db8::1]");
    assert_eq!(ipv6.ascii_serialization(), "https://[2001:db8::1]:8443");
    assert_eq!(ipv6, Origin::new("HTTPS", "2001:db8::1", Some(8443)));
    assert_eq!(ipv6, Origin::new("https", "[2001:0db8::1]", Some(8443)));
}

#[test]
fn invalid_and_relative_urls_return_errors_without_panicking() {
    for input in [
        "",
        "not a URL",
        "/relative",
        "//example.com",
        "https://",
        "https://example.com:65536",
        "https://[invalid]/",
        "https://exa mple.com",
    ] {
        assert_eq!(
            Origin::parse(input),
            Err(SecurityError::InvalidOrigin(input.to_owned()))
        );
    }
}

#[test]
fn blob_urls_inherit_standard_tuple_origins() {
    assert_eq!(
        Origin::parse("blob:https://EXAMPLE.com:443/id").unwrap(),
        Origin::parse("https://example.com/").unwrap()
    );
    assert!(Origin::parse("blob:null/id").unwrap().is_opaque());
}

#[test]
fn browser_internal_origins_remain_host_scoped() {
    let welcome = Origin::parse("byui://welcome/page").unwrap();
    assert_eq!(welcome, Origin::new("byui", "welcome", None));
    assert_eq!(welcome.ascii_serialization(), "byui://welcome");
    let zero_port = Origin::parse("byui://welcome:0/").unwrap();
    assert_ne!(welcome, zero_port);
    assert_eq!(zero_port.ascii_serialization(), "byui://welcome:0");
    assert_ne!(welcome, Origin::parse("byui://settings/").unwrap());
    assert!(Origin::parse("byui:hostless").unwrap().is_opaque());
}

#[test]
fn opaque_origins_have_unique_identity_but_clones_keep_identity() {
    let mut identities = HashSet::new();
    for input in [
        "file:///tmp/page.html",
        "data:text/html,hello",
        "about:blank",
        "custom://host/path",
        "blob:null/id",
    ] {
        let first = Origin::parse(input).unwrap();
        let second = Origin::parse(input).unwrap();
        assert!(first.is_opaque());
        assert_eq!(first.ascii_serialization(), "null");
        assert!(same_origin(&first, &first.clone()));
        assert!(!same_origin(&first, &second));
        assert_ne!(
            StorageKey::new(first.clone()),
            StorageKey::new(second.clone())
        );
        assert!(identities.insert(first));
        assert!(identities.insert(second));
    }
    assert!(identities.insert(Origin::opaque()));
    assert!(identities.insert(Origin::new("opaque", "", None)));
    assert!(identities.insert(Origin::new("OPAQUE", "", None)));
}

#[test]
fn opaque_identity_cannot_share_permission_or_receive_storage_access() {
    let first = Origin::opaque();
    let second = Origin::opaque();
    let mut policy = PermissionPolicy::new();
    policy.grant(first.clone(), PermissionKind::Storage);
    assert_eq!(
        policy.check(&first, PermissionKind::Storage),
        PermissionState::Granted
    );
    assert_eq!(
        policy.check(&second, PermissionKind::Storage),
        PermissionState::Denied
    );
    let context = RendererSecurityContext::new(first, StoragePermission::Allowed);
    assert!(!context.can_read_storage());
    assert!(!context.can_write_storage());
}
