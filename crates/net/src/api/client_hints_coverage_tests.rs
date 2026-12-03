//! Edge-case coverage for [`ClientHints`]: `Accept-CH` parsing, multiple
//! headers, origin keying, trustworthiness, and the on-disk store format.

use std::path::PathBuf;

use http::HeaderValue;

use super::client_hints::{ClientHints, PREFERS_COLOR_SCHEME};

fn url(text: &str) -> url::Url {
    url::Url::parse(text).unwrap()
}

fn accept_values(hints: &ClientHints, at: &str, values: &[&'static str]) {
    let values: Vec<HeaderValue> = values
        .iter()
        .map(|value| HeaderValue::from_static(value))
        .collect();
    hints.record_accept_ch(&url(at), values.iter());
}

fn accept(hints: &ClientHints, at: &str, value: &'static str) {
    accept_values(hints, at, &[value]);
}

fn sent(hints: &ClientHints, to: &str) -> Vec<String> {
    hints
        .request_headers(&url(to))
        .into_iter()
        .map(|(name, value)| format!("{name}: {}", value.to_str().unwrap()))
        .collect()
}

const LIGHT: &str = "sec-ch-prefers-color-scheme: light";
const DARK: &str = "sec-ch-prefers-color-scheme: dark";
const HINT: &str = "Sec-CH-Prefers-Color-Scheme";

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "byui-client-hints-coverage-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn header_name_constant_is_lowercase() {
    assert_eq!(PREFERS_COLOR_SCHEME, "sec-ch-prefers-color-scheme");
}

#[test]
fn default_preference_is_light_and_can_be_toggled() {
    let hints = ClientHints::new();
    assert!(!hints.prefers_dark());
    hints.set_prefers_dark(true);
    assert!(hints.prefers_dark());
    hints.set_prefers_dark(false);
    assert!(!hints.prefers_dark());
}

#[test]
fn accept_ch_tokens_are_case_insensitive_and_trimmed() {
    for value in [
        "sec-ch-prefers-color-scheme",
        "SEC-CH-PREFERS-COLOR-SCHEME",
        "Sec-CH-Prefers-Color-Scheme",
        "  Sec-CH-Prefers-Color-Scheme  ",
        "Downlink,Sec-CH-Prefers-Color-Scheme",
        "Downlink ,\tSec-CH-Prefers-Color-Scheme\t, RTT",
        ",Sec-CH-Prefers-Color-Scheme,",
    ] {
        let hints = ClientHints::new();
        accept(&hints, "https://a.example/", value);
        assert_eq!(sent(&hints, "https://a.example/"), [LIGHT], "{value:?}");
    }
}

#[test]
fn unsupported_hints_alone_clear_an_existing_opt_in() {
    let hints = ClientHints::new();
    accept(&hints, "https://a.example/", HINT);
    // A present header without any supported hint replaces the opt-in set
    // with the empty set.
    accept(&hints, "https://a.example/", "Downlink, RTT, Sec-CH-UA");
    assert!(sent(&hints, "https://a.example/").is_empty());
}

#[test]
fn unsupported_hints_never_opt_in_a_new_origin() {
    let hints = ClientHints::new();
    accept(&hints, "https://a.example/", "Sec-CH-UA, Sec-CH-UA-Mobile");
    assert!(sent(&hints, "https://a.example/").is_empty());
    accept(&hints, "https://a.example/", "");
    assert!(sent(&hints, "https://a.example/").is_empty());
}

#[test]
fn absent_header_leaves_opt_ins_untouched() {
    let hints = ClientHints::new();
    accept(&hints, "https://a.example/", HINT);
    hints.record_accept_ch(&url("https://a.example/"), std::iter::empty());
    assert_eq!(sent(&hints, "https://a.example/"), [LIGHT]);
}

#[test]
fn multiple_accept_ch_headers_are_combined() {
    let hints = ClientHints::new();
    accept_values(&hints, "https://a.example/", &["Downlink", HINT]);
    assert_eq!(sent(&hints, "https://a.example/"), [LIGHT]);
    // Two headers both naming the hint do not duplicate it.
    let hints = ClientHints::new();
    accept_values(
        &hints,
        "https://a.example/",
        &[HINT, "sec-ch-prefers-color-scheme"],
    );
    assert_eq!(sent(&hints, "https://a.example/"), [LIGHT]);
}

#[test]
fn repeating_the_same_accept_ch_keeps_one_header() {
    let hints = ClientHints::new();
    accept(&hints, "https://a.example/", HINT);
    accept(&hints, "https://a.example/", HINT);
    assert_eq!(sent(&hints, "https://a.example/").len(), 1);
}

#[test]
fn non_utf8_header_values_are_present_but_name_no_hints() {
    let hints = ClientHints::new();
    accept(&hints, "https://a.example/", HINT);
    let opaque = HeaderValue::from_bytes(&[0xff, 0xfe]).unwrap();
    hints.record_accept_ch(&url("https://a.example/"), [opaque].iter());
    assert!(sent(&hints, "https://a.example/").is_empty());
}

#[test]
fn opt_ins_are_keyed_by_scheme_host_and_port() {
    let hints = ClientHints::new();
    accept(&hints, "https://a.example/", HINT);
    assert_eq!(
        sent(&hints, "https://a.example/other/path?q=1#frag"),
        [LIGHT]
    );
    // The default port is the same origin.
    assert_eq!(sent(&hints, "https://a.example:443/"), [LIGHT]);
    // Different port, scheme, host, or subdomain are other origins.
    assert!(sent(&hints, "https://a.example:8443/").is_empty());
    assert!(sent(&hints, "http://a.example/").is_empty());
    assert!(sent(&hints, "https://b.example/").is_empty());
    assert!(sent(&hints, "https://www.a.example/").is_empty());
    assert!(sent(&hints, "https://a.example.evil.test/").is_empty());
}

#[test]
fn explicit_ports_are_distinct_origins() {
    let hints = ClientHints::new();
    accept(&hints, "https://a.example:8443/", HINT);
    assert_eq!(sent(&hints, "https://a.example:8443/x"), [LIGHT]);
    assert!(sent(&hints, "https://a.example/").is_empty());
}

#[test]
fn insecure_schemes_and_non_loopback_http_hosts_are_ignored() {
    let hints = ClientHints::new();
    for at in [
        "http://example.com/",
        "http://127.0.0.2/",
        "http://localhost.example/",
        "http://192.168.0.1/",
        "ftp://example.com/",
        "ws://localhost/",
        "data:text/plain,hi",
        "file:///tmp/x",
    ] {
        accept(&hints, at, HINT);
        assert!(hints.request_headers(&url(at)).is_empty(), "{at}");
    }
}

#[test]
fn loopback_http_hosts_may_opt_in() {
    for at in [
        "http://localhost/",
        "http://localhost:3000/",
        "http://127.0.0.1/",
        "http://127.0.0.1:8080/x",
        "http://[::1]/",
        "http://[::1]:9000/",
    ] {
        let hints = ClientHints::new();
        accept(&hints, at, HINT);
        assert_eq!(sent(&hints, at), [LIGHT], "{at}");
    }
}

#[test]
fn https_on_loopback_and_arbitrary_hosts_opt_in() {
    let hints = ClientHints::new();
    accept(&hints, "https://localhost/", HINT);
    accept(&hints, "https://203.0.113.9/", HINT);
    assert_eq!(sent(&hints, "https://localhost/"), [LIGHT]);
    assert_eq!(sent(&hints, "https://203.0.113.9/"), [LIGHT]);
}

#[test]
fn header_value_follows_the_live_preference() {
    let hints = ClientHints::new();
    accept(&hints, "https://a.example/", HINT);
    assert_eq!(sent(&hints, "https://a.example/"), [LIGHT]);
    hints.set_prefers_dark(true);
    assert_eq!(sent(&hints, "https://a.example/"), [DARK]);
    hints.set_prefers_dark(false);
    assert_eq!(sent(&hints, "https://a.example/"), [LIGHT]);
}

#[test]
fn store_format_is_one_tab_separated_line_per_origin() {
    let dir = temp_dir("format");
    let path = dir.join("nested").join("hints");
    let hints = ClientHints::with_store(&path);
    accept(&hints, "https://b.example/", HINT);
    accept(&hints, "https://a.example:8443/", HINT);
    // The parent directory is created on demand.
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        text,
        "https://a.example:8443\tsec-ch-prefers-color-scheme\n\
         https://b.example\tsec-ch-prefers-color-scheme\n"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn clearing_an_opt_in_rewrites_the_store_without_it() {
    let dir = temp_dir("clear");
    let path = dir.join("hints");
    let hints = ClientHints::with_store(&path);
    accept(&hints, "https://a.example/", HINT);
    accept(&hints, "https://b.example/", HINT);
    accept(&hints, "https://a.example/", "");
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text, "https://b.example\tsec-ch-prefers-color-scheme\n");
    accept(&hints, "https://b.example/", "");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unchanged_or_rejected_headers_do_not_touch_the_store() {
    let dir = temp_dir("unchanged");
    let path = dir.join("hints");
    let hints = ClientHints::with_store(&path);
    accept(&hints, "https://a.example/", HINT);
    std::fs::remove_file(&path).unwrap();
    // Re-sending the same set changes nothing, so nothing is written.
    accept(&hints, "https://a.example/", "sec-ch-prefers-color-scheme");
    assert!(!path.exists());
    // Insecure origins and withdrawals of unknown origins also write nothing.
    accept(&hints, "http://insecure.example/", HINT);
    accept(&hints, "https://never-seen.example/", "");
    assert!(!path.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn missing_store_file_starts_empty() {
    let dir = temp_dir("missing");
    let hints = ClientHints::with_store(dir.join("nope"));
    assert!(sent(&hints, "https://a.example/").is_empty());
    assert!(!hints.prefers_dark());
}

#[test]
fn unreadable_store_path_starts_empty() {
    let dir = temp_dir("unreadable");
    std::fs::create_dir_all(&dir).unwrap();
    // A directory cannot be read as a file.
    let hints = ClientHints::with_store(&dir);
    assert!(sent(&hints, "https://a.example/").is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn corrupted_store_lines_are_skipped_and_good_ones_kept() {
    let dir = temp_dir("corrupt");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("hints");
    std::fs::write(
        &path,
        "no tab here\n\
         \n\
         https://good.example\tsec-ch-prefers-color-scheme\n\
         https://unsupported.example\tsec-ch-ua\n\
         https://empty.example\t\n\
         https://padded.example\t sec-ch-ua , sec-ch-prefers-color-scheme \n\
         https://upper.example\tSec-CH-Prefers-Color-Scheme\n\
         https://crlf.example\tsec-ch-prefers-color-scheme\r\n\
         \t\n",
    )
    .unwrap();
    let hints = ClientHints::with_store(&path);
    assert_eq!(sent(&hints, "https://good.example/"), [LIGHT]);
    assert!(sent(&hints, "https://unsupported.example/").is_empty());
    assert!(sent(&hints, "https://empty.example/").is_empty());
    assert_eq!(sent(&hints, "https://padded.example/"), [LIGHT]);
    assert_eq!(sent(&hints, "https://crlf.example/"), [LIGHT]);
    // The store is case-sensitive about hint tokens, unlike `Accept-CH`.
    assert!(sent(&hints, "https://upper.example/").is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn invalid_utf8_store_is_treated_as_unreadable() {
    let dir = temp_dir("utf8");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("hints");
    std::fs::write(&path, [0xff, 0xfe, 0x00, 0x09]).unwrap();
    let hints = ClientHints::with_store(&path);
    assert!(sent(&hints, "https://a.example/").is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn store_round_trips_multiple_origins_and_survives_updates() {
    let dir = temp_dir("roundtrip");
    let path = dir.join("hints");
    let first = ClientHints::with_store(&path);
    accept(&first, "https://a.example/", HINT);
    accept(&first, "http://localhost:3000/", HINT);
    drop(first);
    let second = ClientHints::with_store(&path);
    assert_eq!(sent(&second, "https://a.example/"), [LIGHT]);
    assert_eq!(sent(&second, "http://localhost:3000/"), [LIGHT]);
    accept(&second, "https://a.example/", "");
    drop(second);
    let third = ClientHints::with_store(&path);
    assert!(sent(&third, "https://a.example/").is_empty());
    assert_eq!(sent(&third, "http://localhost:3000/"), [LIGHT]);
    // The color scheme preference itself is never persisted.
    assert!(!third.prefers_dark());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unwritable_store_does_not_panic_or_lose_in_memory_state() {
    let dir = temp_dir("unwritable");
    std::fs::create_dir_all(&dir).unwrap();
    // The store path is a directory, so writes fail.
    let hints = ClientHints::with_store(&dir);
    accept(&hints, "https://a.example/", HINT);
    assert_eq!(sent(&hints, "https://a.example/"), [LIGHT]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn store_whose_parent_is_a_file_does_not_panic() {
    let dir = temp_dir("parentfile");
    std::fs::create_dir_all(&dir).unwrap();
    let blocker = dir.join("blocker");
    std::fs::write(&blocker, "x").unwrap();
    let hints = ClientHints::with_store(blocker.join("hints"));
    accept(&hints, "https://a.example/", HINT);
    assert_eq!(sent(&hints, "https://a.example/"), [LIGHT]);
    let _ = std::fs::remove_dir_all(&dir);
}
