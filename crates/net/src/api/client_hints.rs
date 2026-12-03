//! HTTP Client Hints (RFC 8942) for user preferences.
//!
//! A server opts in to a hint by listing it in an `Accept-CH` response
//! header on a secure document response; the browser then sends that hint's
//! header on later requests to the same origin. Only the user-preference
//! hint `Sec-CH-Prefers-Color-Scheme` (User Preference Media Features
//! Client Hints) is supported: sites such as Google choose their dark theme
//! from it rather than from CSS.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use http::{HeaderName, HeaderValue};

/// The `Sec-CH-Prefers-Color-Scheme` request header.
pub const PREFERS_COLOR_SCHEME: &str = "sec-ch-prefers-color-scheme";

/// The hints this browser can send, lowercased.
const SUPPORTED: &[&str] = &[PREFERS_COLOR_SCHEME];

/// The browser's client-hint preferences and each origin's `Accept-CH`
/// opt-ins, shared by a [`crate::RequestController`] and the browser UI.
///
/// Opt-ins are recorded from responses to `document` requests on
/// potentially trustworthy URLs (`https:`, or `http:` on a loopback host)
/// and apply to every later request whose URL has the same origin. A new
/// `Accept-CH` from an origin replaces its earlier opt-ins, and an empty one
/// clears them. With a store path, opt-ins persist across launches like
/// other site data.
///
/// Limitations: only `Sec-CH-Prefers-Color-Scheme` is sent; `Critical-CH`
/// retries, delegation to third-party origins through Permissions Policy,
/// and `<meta http-equiv="Accept-CH">` are not implemented, so the first
/// load of an origin that has never opted in goes out without hints.
#[derive(Debug, Default)]
pub struct ClientHints {
    prefers_dark: AtomicBool,
    /// Opted-in hints by ASCII-serialized origin.
    accepted: Mutex<BTreeMap<String, BTreeSet<String>>>,
    /// Where opt-ins are saved, one `origin<TAB>hint,hint` line each.
    store: Option<PathBuf>,
}

impl ClientHints {
    /// Client hints with no opt-ins, kept in memory, and a light color
    /// scheme preference.
    pub fn new() -> Self {
        Self::default()
    }

    /// Client hints whose opt-ins are loaded from, and saved to, the file
    /// at `store`. A missing or unreadable file starts with no opt-ins.
    pub fn with_store(store: impl Into<PathBuf>) -> Self {
        let store = store.into();
        let mut accepted = BTreeMap::new();
        match std::fs::read_to_string(&store) {
            Ok(text) => {
                for line in text.lines() {
                    let Some((origin, hints)) = line.split_once('\t') else {
                        continue;
                    };
                    let hints: BTreeSet<String> = hints
                        .split(',')
                        .map(str::trim)
                        .filter(|hint| SUPPORTED.contains(hint))
                        .map(str::to_owned)
                        .collect();
                    if !hints.is_empty() {
                        accepted.insert(origin.to_owned(), hints);
                    }
                }
                log::debug!("loaded client-hint opt-ins for {} origins", accepted.len());
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => log::warn!("could not read client-hint opt-ins: {error}"),
        }
        Self {
            prefers_dark: AtomicBool::new(false),
            accepted: Mutex::new(accepted),
            store: Some(store),
        }
    }

    /// Sets whether the user prefers a dark color scheme, which is what
    /// `Sec-CH-Prefers-Color-Scheme` reports from now on.
    pub fn set_prefers_dark(&self, dark: bool) {
        self.prefers_dark.store(dark, Ordering::Relaxed);
    }

    /// Whether the user prefers a dark color scheme.
    pub fn prefers_dark(&self) -> bool {
        self.prefers_dark.load(Ordering::Relaxed)
    }

    /// The hint headers to send with a request to `url`: those its origin
    /// opted in to.
    pub(crate) fn request_headers(&self, url: &url::Url) -> Vec<(HeaderName, HeaderValue)> {
        let origin = url.origin().ascii_serialization();
        let accepted = self.accepted.lock().unwrap_or_else(|e| e.into_inner());
        let Some(hints) = accepted.get(&origin) else {
            return Vec::new();
        };
        hints
            .iter()
            .filter_map(|hint| match hint.as_str() {
                PREFERS_COLOR_SCHEME => Some((
                    HeaderName::from_static(PREFERS_COLOR_SCHEME),
                    HeaderValue::from_static(if self.prefers_dark() { "dark" } else { "light" }),
                )),
                _ => None,
            })
            .collect()
    }

    /// Records the `Accept-CH` header `values` of a document response from
    /// `url`. Responses from URLs that are not potentially trustworthy are
    /// ignored.
    pub(crate) fn record_accept_ch<'a>(
        &self,
        url: &url::Url,
        values: impl Iterator<Item = &'a HeaderValue>,
    ) {
        let trustworthy = url.scheme() == "https"
            || (url.scheme() == "http"
                && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")));
        if !trustworthy {
            return;
        }
        let mut present = false;
        let hints: BTreeSet<String> = values
            .inspect(|_| present = true)
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .map(|hint| hint.trim().to_ascii_lowercase())
            .filter(|hint| SUPPORTED.contains(&hint.as_str()))
            .collect();
        if !present {
            return;
        }
        let origin = url.origin().ascii_serialization();
        let mut accepted = self.accepted.lock().unwrap_or_else(|e| e.into_inner());
        let changed = if hints.is_empty() {
            accepted.remove(&origin).is_some()
        } else {
            accepted.insert(origin.clone(), hints.clone()) != Some(hints)
        };
        if changed {
            log::debug!("client-hint opt-ins updated for {origin}");
            self.save(&accepted);
        }
    }

    fn save(&self, accepted: &BTreeMap<String, BTreeSet<String>>) {
        let Some(store) = &self.store else {
            return;
        };
        let text: String = accepted
            .iter()
            .map(|(origin, hints)| {
                let hints: Vec<&str> = hints.iter().map(String::as_str).collect();
                format!("{origin}\t{}\n", hints.join(","))
            })
            .collect();
        if let Some(parent) = store.parent()
            && let Err(error) = std::fs::create_dir_all(parent)
        {
            log::warn!("could not save client-hint opt-ins: {error}");
            return;
        }
        if let Err(error) = std::fs::write(store, text) {
            log::warn!("could not save client-hint opt-ins: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> url::Url {
        url::Url::parse(text).unwrap()
    }

    fn accept(hints: &ClientHints, at: &str, value: &'static str) {
        hints.record_accept_ch(&url(at), [HeaderValue::from_static(value)].iter());
    }

    fn sent(hints: &ClientHints, to: &str) -> Vec<String> {
        hints
            .request_headers(&url(to))
            .into_iter()
            .map(|(name, value)| format!("{name}: {}", value.to_str().unwrap()))
            .collect()
    }

    #[test]
    fn opted_in_origins_get_the_current_color_scheme() {
        let hints = ClientHints::new();
        assert!(sent(&hints, "https://www.google.com/").is_empty());
        accept(
            &hints,
            "https://www.google.com/",
            "Downlink, Sec-CH-Prefers-Color-Scheme",
        );
        assert_eq!(
            sent(&hints, "https://www.google.com/search?q=x"),
            ["sec-ch-prefers-color-scheme: light"]
        );
        hints.set_prefers_dark(true);
        assert_eq!(
            sent(&hints, "https://www.google.com/"),
            ["sec-ch-prefers-color-scheme: dark"]
        );
        // Other origins, even other subdomains, did not opt in.
        assert!(sent(&hints, "https://mail.google.com/").is_empty());
        // A later empty `Accept-CH` withdraws the opt-in.
        accept(&hints, "https://www.google.com/", "");
        assert!(sent(&hints, "https://www.google.com/").is_empty());
    }

    #[test]
    fn insecure_origins_cannot_opt_in() {
        let hints = ClientHints::new();
        accept(&hints, "http://example.com/", "Sec-CH-Prefers-Color-Scheme");
        assert!(sent(&hints, "http://example.com/").is_empty());
        accept(
            &hints,
            "http://localhost:8080/",
            "Sec-CH-Prefers-Color-Scheme",
        );
        assert_eq!(sent(&hints, "http://localhost:8080/a").len(), 1);
    }

    #[test]
    fn opt_ins_persist_in_the_store() {
        let dir = std::env::temp_dir().join(format!(
            "byui-client-hints-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let path = dir.join("client-hints");
        let _ = std::fs::remove_dir_all(&dir);
        let hints = ClientHints::with_store(&path);
        accept(
            &hints,
            "https://www.google.com/",
            "Sec-CH-Prefers-Color-Scheme",
        );
        let reopened = ClientHints::with_store(&path);
        reopened.set_prefers_dark(true);
        assert_eq!(
            sent(&reopened, "https://www.google.com/"),
            ["sec-ch-prefers-color-scheme: dark"]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
