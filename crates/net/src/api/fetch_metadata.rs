//! Browser-generated request metadata: the default `Accept` value, Fetch
//! Metadata (`Sec-Fetch-*`), `Upgrade-Insecure-Requests`, and the
//! low-entropy User-Agent Client Hints (`Sec-CH-UA*`).
//!
//! These are the headers Chromium attaches to every request on top of the
//! caller's own, so servers that branch on them (sites choosing between a
//! modern and a legacy page, CSRF defenses keyed on `Sec-Fetch-Site`) see
//! this browser the way they see Chrome. [`request_headers`] builds the set
//! for one HTTP hop; browser [`crate::RequestPolicyService`] implementations
//! return it, together with the identity headers they own, from
//! [`crate::RequestPolicyService::generated_request_headers`].
//!
//! `Accept` is different: Fetch adds it itself when the caller set none, so
//! every request gets it, and [`default_accept`] only exposes the values.

use http::{HeaderName, HeaderValue};
use url::Url;

use crate::api::{
    error::RequestError,
    headers::Headers,
    request::{Origin, Request, RequestDestination, RequestMode},
};

/// The `Accept` value for document navigations: HTML and XML documents,
/// then anything. Chrome's value also lists image formats and signed
/// exchanges; this browser does not render signed exchanges, so it does not
/// advertise them.
pub const DOCUMENT_ACCEPT: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";

/// The `Accept` value for images: WebP (the one format beyond the image/*
/// baseline that servers negotiate on and the renderer decodes), any other
/// image, then anything.
pub const IMAGE_ACCEPT: &str = "image/webp,image/*,*/*;q=0.8";

/// The `Accept` value for stylesheets, as Chrome and the Fetch standard use.
pub const STYLE_ACCEPT: &str = "text/css,*/*;q=0.1";

/// The `Accept` value for every other destination.
pub const ANY_ACCEPT: &str = "*/*";

/// The `Accept` header value Fetch adds to a request with `destination`
/// whose caller set no `Accept` of its own.
pub fn default_accept(destination: RequestDestination) -> &'static str {
    match destination {
        RequestDestination::Document => DOCUMENT_ACCEPT,
        RequestDestination::Image => IMAGE_ACCEPT,
        RequestDestination::Style => STYLE_ACCEPT,
        _ => ANY_ACCEPT,
    }
}

/// The `Sec-Fetch-Dest` token for `destination`. Requests without a
/// destination, such as `fetch()` and XHR (including JSON and text loads),
/// report `empty`.
pub fn sec_fetch_dest(destination: RequestDestination) -> &'static str {
    match destination {
        RequestDestination::Document => "document",
        RequestDestination::Image => "image",
        RequestDestination::Script => "script",
        RequestDestination::Style => "style",
        RequestDestination::Font => "font",
        RequestDestination::Worker => "worker",
        RequestDestination::Audio => "audio",
        RequestDestination::Video => "video",
        RequestDestination::Empty | RequestDestination::Json | RequestDestination::Text => "empty",
    }
}

/// The `Sec-Fetch-Mode` token for `mode`.
///
/// The token reports the request's actual mode. Limitation: the browser's
/// trusted page loader fetches element subresources (scripts, stylesheets,
/// images) in `cors` mode so it can read their bodies, so those report
/// `cors` where Chrome reports `no-cors`.
pub fn sec_fetch_mode(mode: RequestMode) -> &'static str {
    match mode {
        RequestMode::Navigate => "navigate",
        RequestMode::Cors => "cors",
        RequestMode::SameOrigin => "same-origin",
        RequestMode::NoCors => "no-cors",
    }
}

/// The `Sec-Fetch-Site` token for `request`'s hop to `target`: how the
/// initiator relates to the target and to every URL the request was
/// redirected through.
///
/// A navigation the user started from browser UI (see
/// [`Request::set_browser_initiated`]) and a request with no initiating
/// origin report `none`. The initiator is the environment's origin, or, when
/// that is absent, the origin of its base URL. The result is the weakest relation over
/// the redirect chain and `target`: `same-origin`, then `same-site`, then
/// `cross-site`.
///
/// Limitation: a browser-initiated navigation stays `none` across redirects
/// rather than degrading on a cross-site hop.
pub fn sec_fetch_site(request: &Request, target: &Url) -> Result<&'static str, RequestError> {
    if request.is_browser_initiated() {
        return Ok("none");
    }
    let environment = request.environment();
    // The browser's trusted subresource loader clears a cross-origin
    // request's origin to keep its body readable, but keeps the document as
    // the base URL; that document is still the initiator Fetch Metadata
    // describes.
    let fallback = environment
        .base_url
        .as_ref()
        .and_then(|base| Origin::from_url(base).ok());
    let Some(origin) = environment.origin.as_ref().or(fallback.as_ref()) else {
        return Ok("none");
    };
    let mut site = "same-origin";
    for url in request.url_list().iter().chain(std::iter::once(target)) {
        let relation = match Origin::from_url(url) {
            Ok(url_origin) if origin.is_same_origin(&url_origin) => "same-origin",
            _ if origin.is_same_site_url(url) => "same-site",
            _ => "cross-site",
        };
        match relation {
            "cross-site" => return Ok("cross-site"),
            "same-site" => site = "same-site",
            _ => {}
        }
    }
    Ok(site)
}

/// Whether `url` is potentially trustworthy in the sense Fetch Metadata and
/// Client Hints use: `https:`/`wss:`, or a loopback host (`localhost`,
/// `*.localhost`, `127.0.0.0/8`, `[::1]`). Only such URLs receive
/// `Sec-Fetch-*` and `Sec-CH-UA*` headers.
pub fn is_potentially_trustworthy(url: &Url) -> bool {
    match url.scheme() {
        "https" | "wss" => true,
        "http" | "ws" => match url.host() {
            Some(url::Host::Domain(domain)) => {
                let domain = domain.trim_end_matches('.').to_ascii_lowercase();
                domain == "localhost" || domain.ends_with(".localhost")
            }
            Some(url::Host::Ipv4(address)) => address.is_loopback(),
            Some(url::Host::Ipv6(address)) => address.is_loopback(),
            None => false,
        },
        _ => false,
    }
}

/// Builds the browser-generated metadata headers Chromium sends for
/// `request`'s hop to `target`, in Chrome's order:
///
/// - `Sec-CH-UA`, `Sec-CH-UA-Mobile`, `Sec-CH-UA-Platform` from
///   [`common::user_agent`], for potentially trustworthy targets;
/// - `Upgrade-Insecure-Requests: 1` for navigations;
/// - `Sec-Fetch-Site`, `Sec-Fetch-Mode`, `Sec-Fetch-Dest`, and, for
///   navigations with user activation, `Sec-Fetch-User: ?1`, for potentially
///   trustworthy targets.
///
/// `User-Agent` and `Accept-Language` are not included: the transport adds
/// them from [`crate::Config`], and browser policies that own a profile set
/// them alongside these. The result uses the generated-header guard, so it
/// can be returned from
/// [`crate::RequestPolicyService::generated_request_headers`].
pub fn request_headers(request: &Request, target: &Url) -> Result<Headers, RequestError> {
    let mut headers = Headers::generated_request_headers();
    let trustworthy = is_potentially_trustworthy(target);
    let mut set = |name: &'static str, value: &'static str| {
        headers.set(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        )
    };
    if trustworthy {
        set("sec-ch-ua", common::user_agent::SEC_CH_UA)?;
        set("sec-ch-ua-mobile", common::user_agent::SEC_CH_UA_MOBILE)?;
        set("sec-ch-ua-platform", common::user_agent::SEC_CH_UA_PLATFORM)?;
    }
    if request.mode() == RequestMode::Navigate {
        set("upgrade-insecure-requests", "1")?;
    }
    if trustworthy {
        set("sec-fetch-site", sec_fetch_site(request, target)?)?;
        set("sec-fetch-mode", sec_fetch_mode(request.mode()))?;
        set("sec-fetch-dest", sec_fetch_dest(request.destination()))?;
        if request.mode() == RequestMode::Navigate && request.has_user_activation() {
            set("sec-fetch-user", "?1")?;
        }
    }
    Ok(headers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FetchEnvironment, InitiatorType};

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    fn sent(request: &Request, target: &str) -> Vec<String> {
        request_headers(request, &url(target))
            .unwrap()
            .iter_raw()
            .map(|(name, value)| format!("{name}: {}", value.to_str().unwrap()))
            .collect()
    }

    fn navigation(target: &str, initiator: Option<&str>) -> Request {
        let mut request = Request::get(target);
        let client = url(initiator.unwrap_or(target));
        request.set_environment(FetchEnvironment::from_url(client).unwrap());
        request.set_mode(RequestMode::Navigate).unwrap();
        request.set_destination(RequestDestination::Document);
        request.set_initiator(InitiatorType::Document);
        request
    }

    #[test]
    fn typed_navigation_matches_chrome() {
        let mut request = navigation("https://www.google.com/", None);
        request.set_browser_initiated(true);
        request.set_user_activation(true);
        assert_eq!(
            sent(&request, "https://www.google.com/"),
            [
                format!("sec-ch-ua: {}", common::user_agent::SEC_CH_UA),
                "sec-ch-ua-mobile: ?0".to_owned(),
                format!(
                    "sec-ch-ua-platform: {}",
                    common::user_agent::SEC_CH_UA_PLATFORM
                ),
                "upgrade-insecure-requests: 1".to_owned(),
                "sec-fetch-site: none".to_owned(),
                "sec-fetch-mode: navigate".to_owned(),
                "sec-fetch-dest: document".to_owned(),
                "sec-fetch-user: ?1".to_owned(),
            ]
        );
    }

    #[test]
    fn link_navigation_reports_its_relation_and_no_user_bit_without_activation() {
        let request = navigation("https://b.example.com/", Some("https://a.example.com/x"));
        let headers = sent(&request, "https://b.example.com/");
        assert!(headers.contains(&"sec-fetch-site: same-site".to_owned()));
        assert!(
            !headers
                .iter()
                .any(|header| header.starts_with("sec-fetch-user"))
        );
        let request = navigation("https://other.test/", Some("https://a.example.com/x"));
        assert!(
            sent(&request, "https://other.test/").contains(&"sec-fetch-site: cross-site".into())
        );
    }

    #[test]
    fn subresources_get_their_destination_and_mode() {
        for (destination, mode, dest, mode_token) in [
            (
                RequestDestination::Script,
                RequestMode::NoCors,
                "script",
                "no-cors",
            ),
            (
                RequestDestination::Style,
                RequestMode::NoCors,
                "style",
                "no-cors",
            ),
            (
                RequestDestination::Image,
                RequestMode::NoCors,
                "image",
                "no-cors",
            ),
            (RequestDestination::Font, RequestMode::Cors, "font", "cors"),
            (
                RequestDestination::Empty,
                RequestMode::Cors,
                "empty",
                "cors",
            ),
            (
                RequestDestination::Json,
                RequestMode::SameOrigin,
                "empty",
                "same-origin",
            ),
        ] {
            let mut request = Request::get("https://site.test/r");
            request.set_environment(
                FetchEnvironment::from_url(url("https://site.test/page")).unwrap(),
            );
            request.set_mode(mode).unwrap();
            request.set_destination(destination);
            let headers = sent(&request, "https://site.test/r");
            assert!(headers.contains(&format!("sec-fetch-dest: {dest}")));
            assert!(headers.contains(&format!("sec-fetch-mode: {mode_token}")));
            assert!(headers.contains(&"sec-fetch-site: same-origin".to_owned()));
            assert!(
                !headers
                    .iter()
                    .any(|h| h.starts_with("upgrade-insecure-requests"))
            );
        }
    }

    #[test]
    fn insecure_targets_get_no_fetch_metadata_or_client_hints() {
        let mut request = navigation("http://example.com/", None);
        request.set_browser_initiated(true);
        assert_eq!(
            sent(&request, "http://example.com/"),
            ["upgrade-insecure-requests: 1"]
        );
        assert!(is_potentially_trustworthy(&url("http://127.0.0.1:8080/")));
        assert!(is_potentially_trustworthy(&url("http://app.localhost/")));
        assert!(is_potentially_trustworthy(&url("http://[::1]/")));
        assert!(!is_potentially_trustworthy(&url("http://10.0.0.1/")));
    }

    #[test]
    fn default_accept_values_follow_the_destination() {
        assert!(default_accept(RequestDestination::Document).starts_with("text/html,"));
        assert_eq!(
            default_accept(RequestDestination::Style),
            "text/css,*/*;q=0.1"
        );
        assert!(default_accept(RequestDestination::Image).starts_with("image/"));
        assert_eq!(default_accept(RequestDestination::Script), "*/*");
        assert_eq!(default_accept(RequestDestination::Empty), "*/*");
    }
}
