//! Coverage for the browser's `User-Agent` string.

use common::USER_AGENT;

#[test]
fn crate_root_reexports_the_module_constant() {
    assert_eq!(USER_AGENT, common::user_agent::USER_AGENT);
}

#[test]
fn follows_chromes_reduced_format() {
    assert!(USER_AGENT.starts_with("Mozilla/5.0 ("), "{USER_AGENT}");
    let after_platform = USER_AGENT
        .split_once(") ")
        .expect("platform token ends with `)`")
        .1;
    assert!(
        after_platform.starts_with("AppleWebKit/537.36 (KHTML, like Gecko) Chrome/"),
        "{USER_AGENT}"
    );
    assert!(after_platform.contains(" Safari/537.36 byui-browser/"));
}

#[test]
fn chrome_version_is_a_major_with_zeroed_minor_parts() {
    let version = USER_AGENT
        .split("Chrome/")
        .nth(1)
        .and_then(|rest| rest.split(' ').next())
        .expect("a Chrome token");
    let parts: Vec<&str> = version.split('.').collect();
    assert_eq!(parts.len(), 4, "{version}");
    assert!(parts[0].parse::<u32>().is_ok_and(|major| major >= 100));
    assert_eq!(&parts[1..], ["0", "0", "0"]);
}

#[test]
fn ends_with_this_crates_version_as_the_product_token() {
    let token = USER_AGENT.rsplit(' ').next().unwrap();
    assert_eq!(token, concat!("byui-browser/", env!("CARGO_PKG_VERSION")));
}

#[test]
fn platform_token_matches_the_build_target() {
    let platform = USER_AGENT
        .split_once('(')
        .and_then(|(_, rest)| rest.split_once(')'))
        .map(|(platform, _)| platform)
        .unwrap();
    if cfg!(target_os = "windows") {
        assert_eq!(platform, "Windows NT 10.0; Win64; x64");
    } else if cfg!(target_os = "macos") {
        assert_eq!(platform, "Macintosh; Intel Mac OS X 10_15_7");
    } else {
        assert_eq!(platform, "X11; Linux x86_64");
    }
}

#[test]
fn is_a_valid_single_line_header_value() {
    assert!(USER_AGENT.bytes().all(|byte| (0x20..0x7f).contains(&byte)));
    assert!(!USER_AGENT.contains("  "));
    assert_eq!(USER_AGENT, USER_AGENT.trim());
    assert!(USER_AGENT.len() < 256);
}

#[test]
fn does_not_look_like_an_unknown_bot() {
    // Sites sniff these tokens; the browser must be recognizable as Chrome
    // compatible and must not claim to be a different product family.
    for forbidden in ["Firefox/", "Edg/", "OPR/", "Android", "Mobile"] {
        assert!(!USER_AGENT.contains(forbidden), "{forbidden}");
    }
}
