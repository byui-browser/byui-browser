//! The browser's identity as sent to web servers and exposed to scripts.

/// The `User-Agent` the browser sends with every HTTP request and reports as
/// `navigator.userAgent`.
///
/// It follows Chrome's reduced User-Agent format (an operating-system token,
/// `AppleWebKit/537.36`, a `Chrome/<major>.0.0.0` version, and
/// `Safari/537.36`) and ends with a `byui-browser/<version>` product token,
/// the way Edge and other Chromium-compatible browsers append theirs. Sites
/// pick the markup they send from this string; with a token they do not
/// recognize, many (Google among them) fall back to legacy pages built for
/// very old browsers, so the browser presents itself as compatible with the
/// engine whose web platform behavior it implements.
///
/// Keeping the trailing product token is deliberate (see
/// `docs/adr/0002-browser-identity-request-headers.md`): Google serves its
/// modern homepage to this exact string and falls back to its legacy "basic
/// HTML" page only when the Chrome-compatible prefix is missing, as with a
/// bare `byui-browser/0.1`. Every HTTP path, including the browser's
/// generated per-hop headers, must send this constant rather than a shorter
/// product-only string.
///
/// The operating-system token matches the platform the browser was built
/// for.
pub const USER_AGENT: &str = concat!(
    "Mozilla/5.0 (",
    platform_token!(),
    ") AppleWebKit/537.36 (KHTML, like Gecko) Chrome/",
    chromium_major!(),
    ".0.0.0 Safari/537.36 byui-browser/",
    env!("CARGO_PKG_VERSION"),
);

/// The Chromium major version the browser's identity claims compatibility
/// with, as used in [`USER_AGENT`] and [`SEC_CH_UA`].
pub const CHROMIUM_MAJOR_VERSION: &str = chromium_major!();

/// The `Sec-CH-UA` low-entropy client hint: the browser's brand list.
///
/// Chromium browsers send it on every request to a potentially trustworthy
/// URL. The list names `Chromium` at [`CHROMIUM_MAJOR_VERSION`], this
/// browser's own `byui-browser` brand at its major version (the same product
/// that ends [`USER_AGENT`]), and a GREASE brand (`Not_A Brand`) so servers
/// cannot depend on an exact list, as the User-Agent Client Hints
/// specification requires.
pub const SEC_CH_UA: &str = concat!(
    "\"Chromium\";v=\"",
    chromium_major!(),
    "\", \"byui-browser\";v=\"",
    env!("CARGO_PKG_VERSION_MAJOR"),
    "\", \"Not_A Brand\";v=\"99\"",
);

/// The `Sec-CH-UA-Mobile` low-entropy client hint: `?0`, a desktop browser.
pub const SEC_CH_UA_MOBILE: &str = "?0";

/// The `Sec-CH-UA-Platform` low-entropy client hint: the quoted platform
/// name (`"macOS"`, `"Windows"`, or `"Linux"`) matching the operating-system
/// token in [`USER_AGENT`].
pub const SEC_CH_UA_PLATFORM: &str = platform_hint!();

// The Chromium major version shared by the User-Agent and client hints. A
// macro, not a constant, so `concat!` can use it.
macro_rules! chromium_major {
    () => {
        "142"
    };
}
use chromium_major;

// The operating-system token of Chrome's reduced User-Agent string for the
// target platform. A macro, not a constant, so `concat!` can use it.
#[cfg(target_os = "windows")]
macro_rules! platform_token {
    () => {
        "Windows NT 10.0; Win64; x64"
    };
}
#[cfg(target_os = "macos")]
macro_rules! platform_token {
    () => {
        "Macintosh; Intel Mac OS X 10_15_7"
    };
}
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
macro_rules! platform_token {
    () => {
        "X11; Linux x86_64"
    };
}
use platform_token;

// The quoted `Sec-CH-UA-Platform` value for the target platform.
#[cfg(target_os = "windows")]
macro_rules! platform_hint {
    () => {
        "\"Windows\""
    };
}
#[cfg(target_os = "macos")]
macro_rules! platform_hint {
    () => {
        "\"macOS\""
    };
}
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
macro_rules! platform_hint {
    () => {
        "\"Linux\""
    };
}
use platform_hint;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_agent_is_chrome_compatible_and_names_the_browser() {
        assert!(USER_AGENT.starts_with("Mozilla/5.0 ("));
        assert!(USER_AGENT.contains(") AppleWebKit/537.36 (KHTML, like Gecko) Chrome/"));
        assert!(USER_AGENT.contains(" Safari/537.36 byui-browser/"));
        assert!(USER_AGENT.ends_with(env!("CARGO_PKG_VERSION")));
        // Valid as an HTTP header value: visible ASCII and spaces only.
        assert!(USER_AGENT.bytes().all(|byte| (0x20..0x7f).contains(&byte)));
    }

    #[test]
    fn client_hints_match_the_user_agent() {
        assert!(USER_AGENT.contains(&format!("Chrome/{CHROMIUM_MAJOR_VERSION}.0.0.0")));
        assert!(SEC_CH_UA.starts_with(&format!("\"Chromium\";v=\"{CHROMIUM_MAJOR_VERSION}\"")));
        assert!(SEC_CH_UA.contains(&format!(
            "\"byui-browser\";v=\"{}\"",
            env!("CARGO_PKG_VERSION_MAJOR")
        )));
        // A GREASE brand keeps servers from matching an exact list.
        assert!(SEC_CH_UA.contains("\"Not_A Brand\";v=\"99\""));
        assert_eq!(SEC_CH_UA_MOBILE, "?0");
        let expected_platform = if USER_AGENT.contains("Macintosh") {
            "\"macOS\""
        } else if USER_AGENT.contains("Windows") {
            "\"Windows\""
        } else {
            "\"Linux\""
        };
        assert_eq!(SEC_CH_UA_PLATFORM, expected_platform);
        for value in [SEC_CH_UA, SEC_CH_UA_MOBILE, SEC_CH_UA_PLATFORM] {
            assert!(value.bytes().all(|byte| (0x20..0x7f).contains(&byte)));
        }
    }
}
