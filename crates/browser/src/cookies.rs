//! Browser-owned, partitioned HTTP cookie storage.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// A portable record for one cookie in a browser profile.
///
/// Storage owners persist these records and restore them with
/// [`CookieStore::from_records`]. `partition` includes the browser profile and
/// top-level-site identity; it is intentionally opaque to callers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CookieRecord {
    /// Opaque browser-profile and top-level-site partition identity.
    pub partition: String,
    /// Cookie name.
    pub name: String,
    /// Cookie value.
    pub value: String,
    /// Canonical domain used for matching.
    pub domain: String,
    /// Whether `domain` must match the target host exactly.
    pub host_only: bool,
    /// Path prefix used for request matching.
    pub path: String,
    /// Whether the cookie is limited to HTTPS requests.
    pub secure: bool,
    /// Whether scripts must not receive the cookie. HTTP requests still do.
    pub http_only: bool,
    /// SameSite policy selected by the response.
    pub same_site: SameSite,
    /// Expiry as seconds since the Unix epoch. `None` is a session cookie.
    pub expires_at: Option<u64>,
    /// Stable creation order used to make the outbound `Cookie` header deterministic.
    pub creation_order: u64,
}

/// SameSite behavior carried by a stored cookie.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SameSite {
    /// Send only in a same-site context.
    Strict,
    /// Send cross-site only for a safe top-level navigation.
    #[default]
    Lax,
    /// Send in either context. Responses selecting this value must also use `Secure`.
    None,
}

/// Target and site context used to select outbound cookies.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CookieRequest<'a> {
    pub(crate) partition: &'a str,
    pub(crate) scheme: &'a str,
    pub(crate) host: &'a str,
    pub(crate) path: &'a str,
    pub(crate) same_site: bool,
    pub(crate) top_level_navigation: bool,
    pub(crate) safe_method: bool,
}

/// Browser-owned cookie state, partitioned by profile and top-level site.
///
/// The store intentionally has no filesystem dependency. A browser profile
/// owner persists [`CookieRecord`] values and restores them before constructing
/// its request controllers. Session records are excluded from snapshots.
#[derive(Clone, Debug, Default)]
pub struct CookieStore {
    records: Vec<CookieRecord>,
    next_creation_order: u64,
}

impl CookieStore {
    /// Creates an empty cookie store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Restores persistent records previously returned by [`Self::persistent_records`].
    ///
    /// Expired or malformed records are discarded before they become visible.
    pub fn from_records(records: impl IntoIterator<Item = CookieRecord>) -> Self {
        let now = SystemTime::now();
        let mut store = Self::new();
        for record in records {
            if record.expires_at.is_some() && valid_record(&record) && !expired(&record, now) {
                store.next_creation_order = store.next_creation_order.max(record.creation_order);
                store.records.push(record);
            }
        }
        store.next_creation_order = store.next_creation_order.saturating_add(1);
        store
    }

    /// Returns non-session, non-expired records for profile persistence.
    pub fn persistent_records(&mut self) -> Vec<CookieRecord> {
        self.prune_expired(SystemTime::now());
        self.records
            .iter()
            .filter(|record| record.expires_at.is_some())
            .cloned()
            .collect()
    }

    /// Stores all valid `Set-Cookie` fields from one approved HTTP response.
    ///
    /// Invalid fields leave existing state unchanged. Fields are deliberately
    /// supplied separately because combining `Set-Cookie` loses attribute
    /// boundaries.
    pub fn store_response(
        &mut self,
        partition: &str,
        scheme: &str,
        host: &str,
        path: &str,
        values: &[net::HeaderValue],
    ) {
        let now = SystemTime::now();
        self.prune_expired(now);
        for value in values {
            let Ok(value) = value.to_str() else { continue };
            let Some(mut record) = parse_set_cookie(partition, scheme, host, path, value, now)
            else {
                continue;
            };
            record.creation_order = self.next_creation_order;
            self.next_creation_order = self.next_creation_order.saturating_add(1);
            self.records
                .retain(|existing| !same_identity(existing, &record));
            if !expired(&record, now) {
                self.records.push(record);
            }
        }
    }

    /// Formats matching cookies as one outbound `Cookie` header.
    pub(crate) fn header_for(&mut self, request: CookieRequest<'_>) -> Option<String> {
        let now = SystemTime::now();
        self.prune_expired(now);
        let mut matches: Vec<_> = self
            .records
            .iter()
            .filter(|record| {
                record.partition == request.partition
                    && domain_matches(record, request.host)
                    && path_matches(&record.path, request.path)
                    && (!record.secure || request.scheme.eq_ignore_ascii_case("https"))
                    && match record.same_site {
                        SameSite::Strict => request.same_site,
                        SameSite::Lax => {
                            request.same_site
                                || (request.top_level_navigation && request.safe_method)
                        }
                        SameSite::None => true,
                    }
            })
            .collect();
        matches.sort_by(|left, right| {
            right
                .path
                .len()
                .cmp(&left.path.len())
                .then(left.creation_order.cmp(&right.creation_order))
        });
        let value = matches
            .into_iter()
            .map(|record| format!("{}={}", record.name, record.value))
            .collect::<Vec<_>>()
            .join("; ");
        (!value.is_empty()).then_some(value)
    }

    fn prune_expired(&mut self, now: SystemTime) {
        self.records.retain(|record| !expired(record, now));
    }
}

fn parse_set_cookie(
    partition: &str,
    scheme: &str,
    host: &str,
    request_path: &str,
    value: &str,
    now: SystemTime,
) -> Option<CookieRecord> {
    let mut fields = value.split(';').map(str::trim);
    let (name, cookie_value) = fields.next()?.split_once('=')?;
    if !valid_token(name) || !valid_value(cookie_value) || host.is_empty() {
        return None;
    }
    let host = host.to_ascii_lowercase();
    let mut record = CookieRecord {
        partition: partition.to_owned(),
        name: name.to_owned(),
        value: cookie_value.to_owned(),
        domain: host.clone(),
        host_only: true,
        path: default_path(request_path),
        secure: false,
        http_only: false,
        same_site: SameSite::Lax,
        expires_at: None,
        creation_order: 0,
    };
    let mut max_age = None;
    for field in fields {
        let (attribute, attribute_value) =
            field.split_once('=').map_or((field, None), |(key, value)| {
                (key.trim(), Some(value.trim()))
            });
        if attribute.eq_ignore_ascii_case("secure") {
            record.secure = true;
            continue;
        }
        if attribute.eq_ignore_ascii_case("httponly") {
            record.http_only = true;
            continue;
        }
        if attribute.eq_ignore_ascii_case("domain") {
            let domain = attribute_value?
                .trim_start_matches('.')
                .to_ascii_lowercase();
            if domain.is_empty() || !host_domain_matches(&host, &domain) {
                return None;
            }
            record.domain = domain;
            record.host_only = false;
        } else if attribute.eq_ignore_ascii_case("path") {
            if let Some(path) = attribute_value.filter(|path| path.starts_with('/')) {
                record.path = path.to_owned();
            }
        } else if attribute.eq_ignore_ascii_case("max-age") {
            let seconds = attribute_value?.parse::<i64>().ok()?;
            max_age = Some(seconds);
        } else if attribute.eq_ignore_ascii_case("expires") && max_age.is_none() {
            record.expires_at = attribute_value.and_then(parse_http_date);
        } else if attribute.eq_ignore_ascii_case("samesite") {
            record.same_site = match attribute_value? {
                value if value.eq_ignore_ascii_case("strict") => SameSite::Strict,
                value if value.eq_ignore_ascii_case("lax") => SameSite::Lax,
                value if value.eq_ignore_ascii_case("none") => SameSite::None,
                _ => continue,
            };
        }
    }
    if let Some(seconds) = max_age {
        record.expires_at = if seconds <= 0 {
            Some(0)
        } else {
            Some(
                now.checked_add(Duration::from_secs(seconds as u64))
                    .and_then(epoch_seconds)
                    .unwrap_or(u64::MAX),
            )
        };
    }
    if record.same_site == SameSite::None && !record.secure {
        return None;
    }
    if record.secure && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    Some(record)
}

fn valid_record(record: &CookieRecord) -> bool {
    !record.partition.is_empty()
        && valid_token(&record.name)
        && valid_value(&record.value)
        && !record.domain.is_empty()
        && record.path.starts_with('/')
        && (record.same_site != SameSite::None || record.secure)
}
fn valid_token(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|byte| {
            byte > 0x20
                && byte < 0x7f
                && !matches!(
                    byte,
                    b'(' | b')'
                        | b'<'
                        | b'>'
                        | b'@'
                        | b','
                        | b';'
                        | b':'
                        | b'\\'
                        | b'"'
                        | b'/'
                        | b'['
                        | b']'
                        | b'?'
                        | b'='
                        | b'{'
                        | b'}'
                )
        })
}
fn valid_value(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| (0x20..0x7f).contains(&byte) && byte != b';' && byte != b',')
}
fn same_identity(left: &CookieRecord, right: &CookieRecord) -> bool {
    left.partition == right.partition
        && left.name == right.name
        && left.domain == right.domain
        && left.path == right.path
}
fn domain_matches(record: &CookieRecord, host: &str) -> bool {
    if record.host_only {
        record.domain.eq_ignore_ascii_case(host)
    } else {
        host_domain_matches(host, &record.domain)
    }
}
fn host_domain_matches(host: &str, domain: &str) -> bool {
    host.eq_ignore_ascii_case(domain)
        || host
            .strip_suffix(domain)
            .is_some_and(|prefix| prefix.ends_with('.'))
}
fn path_matches(cookie_path: &str, request_path: &str) -> bool {
    request_path == cookie_path
        || request_path
            .strip_prefix(cookie_path)
            .is_some_and(|rest| cookie_path.ends_with('/') || rest.starts_with('/'))
}
fn default_path(path: &str) -> String {
    if !path.starts_with('/') || path == "/" {
        "/".into()
    } else {
        path.rsplit_once('/')
            .map(|(prefix, _)| {
                if prefix.is_empty() {
                    "/".into()
                } else {
                    format!("{prefix}/")
                }
            })
            .unwrap_or_else(|| "/".into())
    }
}
fn epoch_seconds(time: SystemTime) -> Option<u64> {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_secs())
}
fn expired(record: &CookieRecord, now: SystemTime) -> bool {
    record
        .expires_at
        .is_some_and(|expiry| epoch_seconds(now).is_some_and(|now| expiry <= now))
}

fn parse_http_date(value: &str) -> Option<u64> {
    let parts: Vec<_> = value.split_whitespace().collect();
    let (day, month, year, clock) = match parts.as_slice() {
        [_, day, month, year, clock, ..] => (*day, *month, *year, *clock),
        _ => return None,
    };
    let day = day.parse::<u32>().ok()?;
    let year = year.parse::<i32>().ok()?;
    let month = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ]
    .iter()
    .position(|candidate| month.eq_ignore_ascii_case(candidate))? as u32
        + 1;
    let mut clock = clock.split(':');
    let hour = clock.next()?.parse::<u32>().ok()?;
    let minute = clock.next()?.parse::<u32>().ok()?;
    let second = clock.next()?.parse::<u32>().ok()?;
    if day == 0 || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let days = days_from_civil(year, month, day)?;
    (days >= 0).then_some(
        days as u64 * 86_400 + u64::from(hour) * 3_600 + u64::from(minute) * 60 + u64::from(second),
    )
}
fn days_from_civil(year: i32, month: u32, day: u32) -> Option<i64> {
    if !(1..=12).contains(&month) || day > 31 {
        return None;
    }
    let year = year - i32::from(month <= 2);
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let month = month as i32;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day as i32 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146_097 + doe - 719_468) as i64)
}

#[cfg(test)]
mod tests {
    use super::*;
    macro_rules! request {
        ($partition:expr, $scheme:expr, $host:expr, $path:expr, $same_site:expr, $navigation:expr, $safe:expr) => {
            CookieRequest {
                partition: $partition,
                scheme: $scheme,
                host: $host,
                path: $path,
                same_site: $same_site,
                top_level_navigation: $navigation,
                safe_method: $safe,
            }
        };
    }
    fn value(value: &'static str) -> net::HeaderValue {
        net::HeaderValue::from_static(value)
    }
    #[test]
    fn applies_domain_path_secure_replacement_and_ordering() {
        let mut store = CookieStore::new();
        store.store_response(
            "p",
            "https",
            "api.example.test",
            "/account/login",
            &[
                value("host=one; Path=/"),
                value("domain=two; Domain=example.test; Path=/account"),
                value("secure=three; Secure"),
            ],
        );
        assert_eq!(
            store
                .header_for(request!(
                    "p",
                    "https",
                    "api.example.test",
                    "/account/settings",
                    true,
                    false,
                    true
                ))
                .as_deref(),
            Some("secure=three; domain=two; host=one")
        );
        assert_eq!(
            store
                .header_for(request!(
                    "p",
                    "http",
                    "api.example.test",
                    "/account/settings",
                    true,
                    false,
                    true
                ))
                .as_deref(),
            Some("domain=two; host=one")
        );
        store.store_response(
            "p",
            "https",
            "api.example.test",
            "/",
            &[value("host=replaced; Path=/")],
        );
        assert!(
            store
                .header_for(request!(
                    "p",
                    "https",
                    "api.example.test",
                    "/",
                    true,
                    false,
                    true
                ))
                .unwrap()
                .contains("host=replaced")
        );
    }
    #[test]
    fn isolates_partitions_and_enforces_samesite_and_expiry() {
        let mut store = CookieStore::new();
        store.store_response(
            "one",
            "https",
            "example.test",
            "/",
            &[
                value("strict=a; SameSite=Strict"),
                value("lax=b; SameSite=Lax"),
                value("none=c; SameSite=None; Secure"),
                value("gone=d; Max-Age=0"),
            ],
        );
        assert_eq!(
            store.header_for(request!(
                "two",
                "https",
                "example.test",
                "/",
                true,
                false,
                true
            )),
            None
        );
        assert_eq!(
            store
                .header_for(request!(
                    "one",
                    "https",
                    "example.test",
                    "/",
                    false,
                    false,
                    true
                ))
                .as_deref(),
            Some("none=c")
        );
        assert_eq!(
            store
                .header_for(request!(
                    "one",
                    "https",
                    "example.test",
                    "/",
                    false,
                    true,
                    true
                ))
                .as_deref(),
            Some("lax=b; none=c")
        );
    }
    #[test]
    fn persistent_records_restore_without_session_cookies() {
        let mut store = CookieStore::new();
        store.store_response(
            "p",
            "https",
            "example.test",
            "/",
            &[value("session=a"), value("saved=b; Max-Age=3600")],
        );
        let mut restored = CookieStore::from_records(store.persistent_records());
        assert_eq!(
            restored
                .header_for(request!(
                    "p",
                    "https",
                    "example.test",
                    "/",
                    true,
                    false,
                    true
                ))
                .as_deref(),
            Some("saved=b")
        );
    }
}
