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
/// The operating-system token matches the platform the browser was built
/// for.
pub const USER_AGENT: &str = concat!(
    "Mozilla/5.0 (",
    platform_token!(),
    ") AppleWebKit/537.36 (KHTML, like Gecko) Chrome/",
    "142",
    ".0.0.0 Safari/537.36 byui-browser/",
    env!("CARGO_PKG_VERSION"),
);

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

#[cfg(test)]
mod tests {
    use super::USER_AGENT;

    #[test]
    fn user_agent_is_chrome_compatible_and_names_the_browser() {
        assert!(USER_AGENT.starts_with("Mozilla/5.0 ("));
        assert!(USER_AGENT.contains(") AppleWebKit/537.36 (KHTML, like Gecko) Chrome/"));
        assert!(USER_AGENT.contains(" Safari/537.36 byui-browser/"));
        assert!(USER_AGENT.ends_with(env!("CARGO_PKG_VERSION")));
        // Valid as an HTTP header value: visible ASCII and spaces only.
        assert!(USER_AGENT.bytes().all(|byte| (0x20..0x7f).contains(&byte)));
    }
}
