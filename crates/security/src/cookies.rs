//! Session-lifetime HTTP cookies validated against browser-owned request context.
//!
//! This implements a conservative RFC 6265bis subset: ASCII name/value pairs,
//! host/domain and path matching, standard HTTP-date expiry, Max-Age, Secure,
//! HttpOnly, prefixes, and schemeful SameSite (default Lax). Nonstandard cookie
//! date formats and nameless cookies are unsupported. Partitioned cookies are
//! rejected until partition keys are enforced end to end. No disk persistence,
//! localhost Secure exception, or Lax-allowing-unsafe grace period is provided.

use std::{
    fmt,
    net::IpAddr,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use url::Url;

const MAX_COOKIE_BYTES: usize = 4096;
const MAX_SITE_COOKIES: usize = 180;
const MAX_COOKIES: usize = 3000;
const MAX_AGE_SECONDS: u64 = 400 * 24 * 60 * 60;

/// Whether a request is made through HTTP or a future script cookie API.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CookieAccess {
    /// Network requests may send and receive HttpOnly cookies.
    Http,
    /// Script APIs cannot read, create, overwrite, or delete HttpOnly cookies.
    Script,
}

/// Cross-site restrictions attached to a cookie.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SameSite {
    /// Send only when the requesting site and every redirect are same-site.
    Strict,
    /// Also allow safe-method top-level navigations. This is the default.
    #[default]
    Lax,
    /// Allow cross-site use; accepted only with Secure over HTTPS.
    None,
}

/// Browser-owned context for selecting cookies or processing one Set-Cookie.
///
/// URL, method, navigation status, and redirect history must come from trusted
/// browser bookkeeping. A missing site fails same-site checks closed. Cookies
/// ignore ports; same-site comparisons use scheme and PSL registrable domain.
#[derive(Debug)]
pub struct CookieRequest<'a> {
    /// URL of the current HTTP(S) hop, including its path.
    pub url: &'a Url,
    /// Initiating document's site URL, or None for opaque/unknown/cross-site
    /// ancestor contexts. Callers must check the top-level site as well.
    pub site_for_cookies: Option<&'a Url>,
    /// All visited URLs, including redirects, in order.
    pub redirect_chain: &'a [Url],
    /// Whether this is an actual browser-authorized top-level navigation.
    pub top_level_navigation: bool,
    /// Whether the current method is GET, HEAD, OPTIONS, or TRACE.
    pub safe_method: bool,
    /// Network or script access, controlling HttpOnly enforcement.
    pub access: CookieAccess,
}

impl CookieRequest<'_> {
    fn is_same_site(&self) -> bool {
        self.site_for_cookies.is_some_and(|site| {
            same_site(site, self.url) && self.redirect_chain.iter().all(|hop| same_site(site, hop))
        })
    }
}

/// A validated cookie; fields are private so callers cannot bypass validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cookie {
    name: String,
    value: String,
    domain: String,
    path: String,
    host_only: bool,
    secure: bool,
    http_only: bool,
    same_site: SameSite,
    expires_at: Option<SystemTime>,
}

impl Cookie {
    /// Returns the case-sensitive cookie name.
    pub fn name(&self) -> &str {
        &self.name
    }
    /// Returns the stored value, including surrounding quotes if supplied.
    pub fn value(&self) -> &str {
        &self.value
    }
    /// Returns the canonical ASCII host or domain, without a leading dot.
    pub fn domain(&self) -> &str {
        &self.domain
    }
    /// Returns the case-sensitive URL path scope.
    pub fn path(&self) -> &str {
        &self.path
    }
    /// Returns whether this cookie is restricted to the exact response host.
    pub fn host_only(&self) -> bool {
        self.host_only
    }
    /// Returns whether sending this cookie requires HTTPS.
    pub fn secure(&self) -> bool {
        self.secure
    }
    /// Returns whether script cookie APIs must hide and protect this cookie.
    pub fn http_only(&self) -> bool {
        self.http_only
    }
    /// Returns the cross-site restriction, including the default Lax policy.
    pub fn same_site(&self) -> SameSite {
        self.same_site
    }
    /// Returns the absolute expiry instant, or None for a session cookie.
    /// Both kinds disappear when their owning browser session is dropped.
    pub fn expires_at(&self) -> Option<SystemTime> {
        self.expires_at
    }

    fn expired(&self, now: SystemTime) -> bool {
        self.expires_at.is_some_and(|expiry| expiry <= now)
    }
    /// Whether this cookie would apply to `host`, ignoring path, Secure,
    /// HttpOnly, and SameSite. Used by inspection tools only.
    fn applies_to_host(&self, host: &str) -> bool {
        if self.host_only {
            host == self.domain
        } else {
            domain_matches(host, &self.domain) && !public_suffix(&self.domain)
        }
    }
    fn same_key(&self, other: &Self) -> bool {
        self.name == other.name
            && self.domain == other.domain
            && self.host_only == other.host_only
            && self.path == other.path
    }
}

/// Reason a Set-Cookie value was ignored. Cookie contents are not included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CookieError {
    /// Invalid URL, cookie syntax, size, or unsupported name/value bytes.
    Invalid,
    /// Domain is unrelated to the response host or is a public suffix.
    Domain,
    /// An insecure response attempted to set or overlay a secure cookie.
    Insecure,
    /// A cross-site subresource attempted to set a Lax or Strict cookie.
    CrossSite,
    /// A script cookie API attempted to set or overwrite HttpOnly state.
    HttpOnly,
    /// A reserved cookie-name prefix did not satisfy its requirements.
    Prefix,
    /// Partitioned cookies need partition-key enforcement before acceptance.
    UnsupportedPartition,
}

impl fmt::Display for CookieError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "cookie rejected: {self:?}")
    }
}
impl std::error::Error for CookieError {}

/// Browser-session cookie storage; use one shared instance across controllers.
///
/// New values replace matching name/domain/host-only/path keys while retaining
/// creation order. Selection sorts longer paths first, then creation order.
/// Expired cookies are removed on writes and hidden on reads. Capacity is
/// bounded to 4096 bytes per Set-Cookie, 180 cookies per registrable site, and
/// 3000 cookies total, evicting older nonsecure cookies before secure cookies.
/// These conservative limits and FIFO eviction are not a complete browser's
/// least-recently-used storage policy. No cookie contents are logged.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CookieJar {
    cookies: Vec<Cookie>,
}

impl CookieJar {
    /// Creates an empty jar that lasts as long as its browser-session owner.
    pub fn new() -> Self {
        Self::default()
    }

    /// Validates and applies one Set-Cookie value against the current hop.
    ///
    /// `now` is a browser-owned wall-clock instant used for deterministic
    /// expiry calculations. Max-Age overrides Expires, nonpositive ages delete,
    /// and lifetimes are capped at 400 days. Rejections leave existing live
    /// cookies unchanged. The caller must authorize credentials and permissions
    /// before invoking this method. HTTP-date parsing supports the three
    /// standard HTTP date forms; other historical cookie date forms are ignored.
    pub fn store_set_cookie(
        &mut self,
        request: &CookieRequest<'_>,
        value: &str,
        now: SystemTime,
    ) -> Result<(), CookieError> {
        let cookie = parse_cookie(request, value, now)?;
        self.cookies.retain(|old| !old.expired(now));
        if request.url.scheme() != "https"
            && self.cookies.iter().any(|old| {
                old.secure
                    && old.name == cookie.name
                    && (domain_matches(&old.domain, &cookie.domain)
                        || domain_matches(&cookie.domain, &old.domain))
                    && path_matches(&cookie.path, &old.path)
            })
        {
            return Err(CookieError::Insecure);
        }
        let existing = self.cookies.iter().position(|old| old.same_key(&cookie));
        if let Some(index) = existing {
            if request.access == CookieAccess::Script && self.cookies[index].http_only {
                return Err(CookieError::HttpOnly);
            }
            if cookie.expired(now) {
                self.cookies.remove(index);
            } else {
                self.cookies[index] = cookie;
            }
        } else if !cookie.expired(now) {
            let site = registrable_domain(&cookie.domain).to_owned();
            while self
                .cookies
                .iter()
                .filter(|old| registrable_domain(&old.domain) == site)
                .count()
                >= MAX_SITE_COOKIES
            {
                self.evict(Some(&site));
            }
            if self.cookies.len() >= MAX_COOKIES {
                self.evict(None);
            }
            self.cookies.push(cookie);
        }
        Ok(())
    }

    /// Returns eligible cookies, sorted for an outgoing Cookie header.
    ///
    /// `now` is the browser's current wall-clock instant. HttpOnly cookies are
    /// excluded for script access. Missing site context allows only SameSite=None
    /// (or Lax safe top-level navigation) cookies. Non-HTTP(S) URLs get none.
    /// The caller must also enforce current permissions and credentials mode.
    pub fn cookies_for_request(
        &self,
        request: &CookieRequest<'_>,
        now: SystemTime,
    ) -> Vec<&Cookie> {
        if !matches!(request.url.scheme(), "http" | "https") {
            return Vec::new();
        }
        let Some(host) = request.url.host_str() else {
            return Vec::new();
        };
        let same_site = request.is_same_site();
        let mut cookies: Vec<_> = self
            .cookies
            .iter()
            .filter(|cookie| {
                !cookie.expired(now)
                    && if cookie.host_only {
                        host == cookie.domain
                    } else {
                        domain_matches(host, &cookie.domain) && !public_suffix(&cookie.domain)
                    }
                    && path_matches(request.url.path(), &cookie.path)
                    && (!cookie.secure || request.url.scheme() == "https")
                    && (!cookie.http_only || request.access == CookieAccess::Http)
                    && match cookie.same_site {
                        SameSite::None => true,
                        SameSite::Strict => same_site,
                        SameSite::Lax => {
                            same_site || (request.top_level_navigation && request.safe_method)
                        }
                    }
            })
            .collect();
        cookies.sort_by_key(|cookie| std::cmp::Reverse(cookie.path.len()));
        cookies
    }

    /// Serializes eligible cookies without exposing any Set-Cookie attributes.
    /// Returns None when no cookie passes URL, expiry, site, and access checks.
    pub fn header_for_request(
        &self,
        request: &CookieRequest<'_>,
        now: SystemTime,
    ) -> Option<String> {
        let header = self
            .cookies_for_request(request, now)
            .iter()
            .map(|cookie| format!("{}={}", cookie.name, cookie.value))
            .collect::<Vec<_>>()
            .join("; ");
        (!header.is_empty()).then_some(header)
    }

    /// Lists every live cookie that applies to `host`, for trusted browser
    /// inspection tools such as the DevTools Storage panel.
    ///
    /// Unlike [`Self::cookies_for_request`], this ignores path, Secure,
    /// HttpOnly, and SameSite, because an inspector shows the host's whole
    /// jar. Host-only cookies match `host` exactly; domain cookies match
    /// `host` and its subdomains. Never build a request header from it. The
    /// caller must authorize the cookie permission first.
    pub fn cookies_for_host(&self, host: &str, now: SystemTime) -> Vec<&Cookie> {
        self.cookies
            .iter()
            .filter(|cookie| !cookie.expired(now) && cookie.applies_to_host(host))
            .collect()
    }

    /// Sets cookie `name` to `value` for `url`'s host from a trusted browser
    /// inspection tool.
    ///
    /// Live cookies named `name` that apply to the host keep their
    /// attributes and only change value. Otherwise a new host-only session
    /// cookie with path `/` is stored, Secure on HTTPS. A name or value that
    /// a Set-Cookie header could not carry, or a non-HTTP(S) URL, returns
    /// [`CookieError::Invalid`]. The caller must authorize the cookie
    /// permission first.
    pub fn set_value_for_url(
        &mut self,
        url: &Url,
        name: &str,
        value: &str,
        now: SystemTime,
    ) -> Result<(), CookieError> {
        if !valid_name(name) || !valid_value(value) {
            return Err(CookieError::Invalid);
        }
        let host = url.host_str().ok_or(CookieError::Invalid)?;
        let mut changed = false;
        for cookie in &mut self.cookies {
            if cookie.name == name && !cookie.expired(now) && cookie.applies_to_host(host) {
                cookie.value = value.to_owned();
                changed = true;
            }
        }
        if changed {
            return Ok(());
        }
        let secure = if url.scheme() == "https" {
            "; Secure"
        } else {
            ""
        };
        let request = CookieRequest {
            url,
            site_for_cookies: Some(url),
            redirect_chain: &[],
            top_level_navigation: true,
            safe_method: true,
            access: CookieAccess::Http,
        };
        self.store_set_cookie(&request, &format!("{name}={value}; Path=/{secure}"), now)
    }

    /// Removes every cookie named `name` that applies to `host`, for trusted
    /// browser inspection tools. Returns whether any cookie was removed.
    pub fn remove_for_host(&mut self, host: &str, name: &str) -> bool {
        let before = self.cookies.len();
        self.cookies
            .retain(|cookie| cookie.name != name || !cookie.applies_to_host(host));
        self.cookies.len() != before
    }

    /// Removes every cookie that applies to `host`, including domain cookies
    /// shared with its parent domain, for trusted browser inspection tools.
    /// Returns how many cookies were removed.
    pub fn clear_for_host(&mut self, host: &str) -> usize {
        let before = self.cookies.len();
        self.cookies.retain(|cookie| !cookie.applies_to_host(host));
        before - self.cookies.len()
    }

    fn evict(&mut self, site: Option<&str>) {
        let eligible =
            |cookie: &Cookie| site.is_none_or(|site| registrable_domain(&cookie.domain) == site);
        let index = self
            .cookies
            .iter()
            .position(|c| eligible(c) && !c.secure)
            .or_else(|| self.cookies.iter().position(eligible))
            .expect("eviction requires a full jar or site");
        self.cookies.remove(index);
    }
}

/// Tests schemeful site equality using the shared Public Suffix List.
/// Non-HTTP(S) URLs never match. IP addresses and single-label hosts match only
/// the same host; ports are ignored. The PSL is updated with the psl dependency.
pub fn same_site(first: &Url, second: &Url) -> bool {
    matches!(first.scheme(), "http" | "https")
        && first.scheme() == second.scheme()
        && first
            .host_str()
            .zip(second.host_str())
            .is_some_and(|(a, b)| registrable_domain(a) == registrable_domain(b))
}

fn is_ip(host: &str) -> bool {
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<IpAddr>()
        .is_ok()
}
fn registrable_domain(host: &str) -> &str {
    if is_ip(host) {
        host
    } else {
        psl::domain_str(host).unwrap_or(host)
    }
}
fn public_suffix(host: &str) -> bool {
    !is_ip(host) && psl::suffix_str(host) == Some(host)
}
fn domain_matches(host: &str, domain: &str) -> bool {
    host == domain
        || (!is_ip(host)
            && host
                .strip_suffix(domain)
                .is_some_and(|prefix| prefix.ends_with('.')))
}
fn path_matches(request: &str, cookie: &str) -> bool {
    request == cookie
        || request
            .strip_prefix(cookie)
            .is_some_and(|tail| cookie.ends_with('/') || tail.starts_with('/'))
}
fn default_path(url: &Url) -> String {
    let path = url.path();
    match path.rfind('/') {
        Some(index) if index > 0 => path[..index].to_owned(),
        _ => "/".to_owned(),
    }
}
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}
fn valid_value(value: &str) -> bool {
    let inner = value
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(value);
    inner
        .bytes()
        .all(|b| matches!(b, 0x21 | 0x23..=0x2b | 0x2d..=0x3a | 0x3c..=0x5b | 0x5d..=0x7e))
}
fn max_age(value: &str, now: SystemTime) -> Option<SystemTime> {
    let digits = value.strip_prefix('-').unwrap_or(value);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if value.starts_with('-') || digits.bytes().all(|b| b == b'0') {
        return Some(UNIX_EPOCH);
    }
    let seconds = digits
        .parse::<u64>()
        .unwrap_or(MAX_AGE_SECONDS)
        .min(MAX_AGE_SECONDS);
    now.checked_add(Duration::from_secs(seconds))
}

fn parse_cookie(
    request: &CookieRequest<'_>,
    raw: &str,
    now: SystemTime,
) -> Result<Cookie, CookieError> {
    if !matches!(request.url.scheme(), "http" | "https")
        || raw.len() > MAX_COOKIE_BYTES
        || raw.bytes().any(|b| b < 0x20 && b != b'\t' || b == 0x7f)
    {
        return Err(CookieError::Invalid);
    }
    let host = request.url.host_str().ok_or(CookieError::Invalid)?;
    let mut parts = raw.split(';');
    let (name, value) = parts
        .next()
        .and_then(|part| part.trim().split_once('='))
        .ok_or(CookieError::Invalid)?;
    let (name, value) = (name.trim(), value.trim());
    if !valid_name(name) || !valid_value(value) {
        return Err(CookieError::Invalid);
    }
    let mut cookie = Cookie {
        name: name.to_owned(),
        value: value.to_owned(),
        domain: host.to_owned(),
        path: default_path(request.url),
        host_only: true,
        secure: false,
        http_only: false,
        same_site: SameSite::Lax,
        expires_at: None,
    };
    let mut domain_attribute = None;
    let mut explicit_root = false;
    let mut age = None;
    for attribute in parts {
        let (key, value) = attribute
            .trim()
            .split_once('=')
            .unwrap_or((attribute.trim(), ""));
        let value = value.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "domain" => {
                if !value.is_empty() {
                    domain_attribute = Some(value);
                }
            }
            "path" => {
                cookie.path = if value.starts_with('/') {
                    value.to_owned()
                } else {
                    default_path(request.url)
                };
                explicit_root = value == "/";
            }
            "secure" => cookie.secure = true,
            "httponly" => cookie.http_only = true,
            "samesite" => {
                cookie.same_site = match value.to_ascii_lowercase().as_str() {
                    "strict" => SameSite::Strict,
                    "none" => SameSite::None,
                    _ => SameSite::Lax,
                }
            }
            "max-age" => {
                if let Some(expiry) = max_age(value, now) {
                    age = Some(expiry);
                }
            }
            "expires" => {
                if let Ok(expiry) = httpdate::parse_http_date(value) {
                    cookie.expires_at = Some(expiry);
                }
            }
            "partitioned" => return Err(CookieError::UnsupportedPartition),
            _ => {}
        }
    }
    if let Some(domain) = domain_attribute {
        let domain = domain.strip_prefix('.').unwrap_or(domain);
        if !domain.is_ascii() || domain.is_empty() || domain.ends_with('.') {
            return Err(CookieError::Domain);
        }
        let domain = url::Host::parse(domain)
            .map_err(|_| CookieError::Domain)?
            .to_string();
        if !domain_matches(host, &domain) || (public_suffix(&domain) && host != domain) {
            return Err(CookieError::Domain);
        }
        cookie.host_only = public_suffix(&domain);
        cookie.domain = domain;
    }
    cookie.expires_at = age.or(cookie.expires_at).map(|expiry| {
        now.checked_add(Duration::from_secs(MAX_AGE_SECONDS))
            .map_or(expiry, |limit| expiry.min(limit))
    });
    if (cookie.secure && request.url.scheme() != "https")
        || (cookie.same_site == SameSite::None && !cookie.secure)
    {
        return Err(CookieError::Insecure);
    }
    if cookie.http_only && request.access == CookieAccess::Script {
        return Err(CookieError::HttpOnly);
    }
    if cookie.same_site != SameSite::None
        && !request.is_same_site()
        && !request.top_level_navigation
    {
        return Err(CookieError::CrossSite);
    }
    let lower_name = cookie.name.to_ascii_lowercase();
    if (lower_name.starts_with("__secure-") && !cookie.secure)
        || (lower_name.starts_with("__host-")
            && (!cookie.secure
                || !cookie.host_only
                || domain_attribute.is_some()
                || !explicit_root))
    {
        return Err(CookieError::Prefix);
    }
    Ok(cookie)
}

#[cfg(test)]
mod inspection_tests {
    use super::*;

    fn request(url: &Url) -> CookieRequest<'_> {
        CookieRequest {
            url,
            site_for_cookies: Some(url),
            redirect_chain: &[],
            top_level_navigation: true,
            safe_method: true,
            access: CookieAccess::Http,
        }
    }

    #[test]
    fn host_listing_includes_every_path_and_http_only_cookie() {
        let now = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        let url = Url::parse("https://shop.example/cart/view").unwrap();
        let mut jar = CookieJar::new();
        jar.store_set_cookie(&request(&url), "sid=1; Path=/; HttpOnly", now)
            .unwrap();
        jar.store_set_cookie(&request(&url), "cart=2; Path=/cart", now)
            .unwrap();
        jar.store_set_cookie(&request(&url), "site=3; Domain=shop.example", now)
            .unwrap();

        let names: Vec<_> = jar
            .cookies_for_host("shop.example", now)
            .iter()
            .map(|cookie| cookie.name())
            .collect();
        assert_eq!(names, ["sid", "cart", "site"]);
        assert!(jar.cookies_for_host("other.example", now).is_empty());
        assert_eq!(jar.cookies_for_host("www.shop.example", now).len(), 1);
    }

    #[test]
    fn inspection_edits_keep_attributes_and_validate_input() {
        let now = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        let url = Url::parse("https://shop.example/").unwrap();
        let mut jar = CookieJar::new();
        jar.store_set_cookie(&request(&url), "sid=1; Path=/app; HttpOnly", now)
            .unwrap();

        jar.set_value_for_url(&url, "sid", "2", now).unwrap();
        let sid = jar.cookies_for_host("shop.example", now)[0].clone();
        assert_eq!(
            (sid.value(), sid.path(), sid.http_only()),
            ("2", "/app", true)
        );

        jar.set_value_for_url(&url, "lang", "en", now).unwrap();
        let lang = jar.cookies_for_host("shop.example", now)[1].clone();
        assert_eq!(
            (lang.path(), lang.secure(), lang.host_only()),
            ("/", true, true)
        );

        assert_eq!(
            jar.set_value_for_url(&url, "bad name", "x", now),
            Err(CookieError::Invalid)
        );
        assert_eq!(
            jar.set_value_for_url(&url, "x", "a;Domain=evil.example", now),
            Err(CookieError::Invalid)
        );

        assert!(jar.remove_for_host("shop.example", "sid"));
        assert!(!jar.remove_for_host("shop.example", "sid"));
        assert_eq!(jar.clear_for_host("shop.example"), 1);
        assert!(jar.cookies_for_host("shop.example", now).is_empty());
    }
}
