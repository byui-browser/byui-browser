//! Browser-owned request security policy primitives.
//!
//! This module deliberately models only the request-time rules currently used
//! by the browser Fetch integration: CSP `connect-src`, active mixed-content
//! blocking, a CORP subset, and MIME/nosniff checks. CSP parsing and
//! response-delivered policy installation remain browser-owned follow-up work.

use url::Url;

/// A supported source expression in a CSP `connect-src` directive.
///
/// The current subset supports `'self'` and exact tuple origins. Host
/// wildcards, scheme sources, nonces, hashes, and parser support are not yet
/// implemented; callers must supply already-trusted policy data through the
/// constructors on [`ContentSecurityPolicy`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConnectSource {
    /// Permits only targets with the client's tuple origin.
    Self_,
    /// Permits targets with this exact HTTP(S) tuple origin.
    Origin(Url),
}

/// Browser-owned CSP `connect-src` policy for one document or worker client.
///
/// The default represents no installed `connect-src` directive and therefore
/// permits requests. [`Self::deny_all`] represents `connect-src 'none'`.
/// The policy does not parse response headers or retain document state; its
/// embedding owner must install a validated instance for each client context.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ContentSecurityPolicy {
    connect_sources: Option<Vec<ConnectSource>>,
    upgrade_insecure_requests: bool,
}

impl ContentSecurityPolicy {
    /// Creates a policy with `connect-src 'none'`, denying every connection.
    #[must_use]
    pub fn deny_all() -> Self {
        Self {
            connect_sources: Some(Vec::new()),
            upgrade_insecure_requests: false,
        }
    }

    /// Creates a policy whose `connect-src` directive contains `sources`.
    ///
    /// Origins must be HTTP(S) tuple origins without credentials, query, or
    /// fragment. An empty source list is equivalent to `connect-src 'none'`.
    pub fn with_connect_sources(
        sources: impl IntoIterator<Item = ConnectSource>,
    ) -> Result<Self, PolicyConfigurationError> {
        let sources: Vec<_> = sources.into_iter().collect();
        for source in &sources {
            if let ConnectSource::Origin(origin) = source {
                validate_origin(origin)?;
            }
        }
        Ok(Self {
            connect_sources: Some(sources),
            upgrade_insecure_requests: false,
        })
    }

    /// Enables the supported Upgrade Insecure Requests subset.
    ///
    /// When a secure client requests an HTTP subresource, the browser replaces
    /// its target with the equivalent HTTPS URL before authorization or network
    /// work. Document navigations remain outside this focused subset.
    #[must_use]
    pub fn with_upgrade_insecure_requests(mut self) -> Self {
        self.upgrade_insecure_requests = true;
        self
    }

    /// Returns whether this policy permits a connection from `client` to
    /// `target`.
    ///
    /// A `'self'` source fails closed when the client URL is unavailable or is
    /// not an HTTP(S) tuple origin. Targets outside HTTP(S) do not match the
    /// supported exact-origin source form.
    #[must_use]
    pub fn allows_connect(&self, client: Option<&Url>, target: &Url) -> bool {
        let Some(sources) = &self.connect_sources else {
            return true;
        };
        sources.iter().any(|source| match source {
            ConnectSource::Self_ => client.is_some_and(|client| same_origin(client, target)),
            ConnectSource::Origin(origin) => same_origin(origin, target),
        })
    }

    /// Returns an HTTPS target when the configured subset upgrades `target`.
    ///
    /// Only HTTP subresources requested by an HTTPS client are upgraded. The
    /// caller supplies whether the request is a document navigation because
    /// document navigation policy is intentionally outside this partial slice.
    #[must_use]
    pub fn upgrade_insecure_request(
        &self,
        client: Option<&Url>,
        target: &Url,
        document_navigation: bool,
    ) -> Option<Url> {
        if !self.upgrade_insecure_requests
            || document_navigation
            || client.is_none_or(|client| client.scheme() != "https")
            || target.scheme() != "http"
        {
            return None;
        }
        let mut upgraded = target.clone();
        upgraded.set_scheme("https").ok()?;
        Some(upgraded)
    }
}

/// Invalid data supplied while configuring browser-owned request policy.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PolicyConfigurationError {
    /// A source was not an HTTP(S) tuple origin without URL components.
    InvalidConnectSource,
}

impl std::fmt::Display for PolicyConfigurationError {
    /// Formats the stable configuration failure category without reflecting a URL.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidConnectSource => formatter.write_str("invalid CSP connect-src origin"),
        }
    }
}

impl std::error::Error for PolicyConfigurationError {}

/// Returns whether active mixed content must be blocked for this request.
///
/// A request is active mixed content only when an HTTPS client requests HTTP
/// script, stylesheet, or worker content. Images and media are intentionally
/// outside this focused slice, as are URL-upgrade behavior and document
/// navigation policy.
#[must_use]
pub fn blocks_active_mixed_content(client: Option<&Url>, target: &Url, active: bool) -> bool {
    active && client.is_some_and(|client| client.scheme() == "https") && target.scheme() == "http"
}

/// Response destination used by the supported MIME/nosniff policy subset.
///
/// The browser maps its Fetch destination to this intentionally small,
/// security-owned classification before evaluating a response. `Other`
/// preserves the response for destinations whose MIME requirements are not
/// part of this slice.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResponseDestination {
    /// An HTML or other document response.
    Document,
    /// An image response.
    Image,
    /// A JavaScript or ECMAScript module response.
    Script,
    /// A CSS stylesheet response.
    Style,
    /// A worker script response.
    Worker,
    /// A destination without a MIME/nosniff requirement in this subset.
    Other,
}

/// Stable reason browser response policy rejected a response before exposure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResponsePolicyError {
    /// A `Cross-Origin-Resource-Policy` value did not allow the client site.
    CrossOriginResourcePolicy,
    /// `X-Content-Type-Options: nosniff` rejected a script, worker, or style.
    MimeType,
}

/// Evaluates the supported response security-policy subset.
///
/// `Cross-Origin-Resource-Policy` is enforced when present: `same-origin`
/// requires matching HTTP(S) tuple origins, `same-site` requires matching
/// schemeful sites, and `cross-origin` permits every client. Missing,
/// malformed, or repeated CORP fields are handled conservatively: missing
/// permits the response, while malformed or repeated fields reject it.
///
/// MIME checking is deliberately limited to script, worker, and stylesheet
/// destinations when `X-Content-Type-Options: nosniff` is present. A missing
/// or incompatible `Content-Type` then rejects the response. Images and
/// documents are not MIME-sniffed or rejected by this subset.
pub fn validate_response_policy(
    client: Option<&Url>,
    response_url: &Url,
    destination: ResponseDestination,
    corp_values: impl IntoIterator<Item = String>,
    nosniff_values: impl IntoIterator<Item = String>,
    content_type_values: impl IntoIterator<Item = String>,
) -> Result<(), ResponsePolicyError> {
    let corp_values: Vec<_> = corp_values.into_iter().collect();
    if !corp_values.is_empty() {
        if corp_values.len() != 1 {
            return Err(ResponsePolicyError::CrossOriginResourcePolicy);
        }
        match corp_values[0].trim().to_ascii_lowercase().as_str() {
            "cross-origin" => {}
            "same-origin" if client.is_some_and(|client| same_origin(client, response_url)) => {}
            "same-site" if client.is_some_and(|client| same_site(client, response_url)) => {}
            _ => return Err(ResponsePolicyError::CrossOriginResourcePolicy),
        }
    }

    let nosniff_values: Vec<_> = nosniff_values.into_iter().collect();
    if nosniff_values
        .iter()
        .any(|value| value.trim().eq_ignore_ascii_case("nosniff"))
        && matches!(
            destination,
            ResponseDestination::Script | ResponseDestination::Worker | ResponseDestination::Style
        )
    {
        let content_type_values: Vec<_> = content_type_values.into_iter().collect();
        if content_type_values.len() != 1
            || !mime_matches(destination, content_type_values[0].as_str())
        {
            return Err(ResponsePolicyError::MimeType);
        }
    }
    Ok(())
}

fn validate_origin(url: &Url) -> Result<(), PolicyConfigurationError> {
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(PolicyConfigurationError::InvalidConnectSource);
    }
    Ok(())
}

fn same_origin(first: &Url, second: &Url) -> bool {
    matches!(first.scheme(), "http" | "https")
        && matches!(second.scheme(), "http" | "https")
        && first.scheme() == second.scheme()
        && first.host_str() == second.host_str()
        && first.port_or_known_default() == second.port_or_known_default()
}

fn same_site(first: &Url, second: &Url) -> bool {
    first.scheme().eq_ignore_ascii_case(second.scheme())
        && first
            .host_str()
            .zip(second.host_str())
            .is_some_and(|(first, second)| {
                psl::domain_str(first)
                    .unwrap_or(first)
                    .eq_ignore_ascii_case(psl::domain_str(second).unwrap_or(second))
            })
}

fn mime_matches(destination: ResponseDestination, value: &str) -> bool {
    let mime = value.split(';').next().unwrap_or_default().trim();
    match destination {
        ResponseDestination::Script | ResponseDestination::Worker => matches!(
            mime.to_ascii_lowercase().as_str(),
            "application/ecmascript"
                | "application/javascript"
                | "application/x-ecmascript"
                | "application/x-javascript"
                | "text/ecmascript"
                | "text/javascript"
        ),
        ResponseDestination::Style => mime.eq_ignore_ascii_case("text/css"),
        ResponseDestination::Document | ResponseDestination::Image | ResponseDestination::Other => {
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connect_sources_match_self_and_exact_origins() {
        let client = Url::parse("https://app.test/page").unwrap();
        let same_origin = Url::parse("https://app.test/data").unwrap();
        let api = Url::parse("https://api.test/data").unwrap();
        let policy = ContentSecurityPolicy::with_connect_sources([
            ConnectSource::Self_,
            ConnectSource::Origin(Url::parse("https://api.test/").unwrap()),
        ])
        .unwrap();

        assert!(policy.allows_connect(Some(&client), &same_origin));
        assert!(policy.allows_connect(Some(&client), &api));
        assert!(!policy.allows_connect(None, &same_origin));
        assert!(!policy.allows_connect(
            Some(&client),
            &Url::parse("https://other.test/data").unwrap()
        ));
    }

    #[test]
    fn invalid_connect_origin_is_rejected() {
        assert_eq!(
            ContentSecurityPolicy::with_connect_sources([ConnectSource::Origin(
                Url::parse("https://api.test/path").unwrap()
            )]),
            Err(PolicyConfigurationError::InvalidConnectSource)
        );
    }

    #[test]
    fn active_mixed_content_is_limited_to_active_destinations() {
        let client = Url::parse("https://app.test/page").unwrap();
        let target = Url::parse("http://cdn.test/script.js").unwrap();

        assert!(blocks_active_mixed_content(Some(&client), &target, true));
        assert!(!blocks_active_mixed_content(Some(&client), &target, false));
        assert!(!blocks_active_mixed_content(
            Some(&Url::parse("http://app.test/page").unwrap()),
            &target,
            true
        ));
    }

    #[test]
    fn upgrade_insecure_requests_upgrades_only_secure_client_subresources() {
        let policy = ContentSecurityPolicy::default().with_upgrade_insecure_requests();
        let client = Url::parse("https://app.test/page").unwrap();
        let target = Url::parse("http://cdn.test/script.js?version=1#source").unwrap();

        assert_eq!(
            policy
                .upgrade_insecure_request(Some(&client), &target, false)
                .unwrap()
                .as_str(),
            "https://cdn.test/script.js?version=1#source"
        );
        assert!(
            policy
                .upgrade_insecure_request(Some(&client), &target, true)
                .is_none()
        );
        assert!(
            policy
                .upgrade_insecure_request(
                    Some(&Url::parse("http://app.test/page").unwrap()),
                    &target,
                    false,
                )
                .is_none()
        );
    }

    #[test]
    fn corp_limits_cross_origin_responses_by_origin_or_site() {
        let client = Url::parse("https://app.example.test/page").unwrap();
        let same_origin = Url::parse("https://app.example.test/app.js").unwrap();
        let same_site = Url::parse("https://cdn.example.test/app.js").unwrap();
        let cross_site = Url::parse("https://other.test/app.js").unwrap();

        assert!(
            validate_response_policy(
                Some(&client),
                &same_origin,
                ResponseDestination::Script,
                ["same-origin".into()],
                [],
                [],
            )
            .is_ok()
        );
        assert_eq!(
            validate_response_policy(
                Some(&client),
                &same_site,
                ResponseDestination::Script,
                ["same-origin".into()],
                [],
                [],
            ),
            Err(ResponsePolicyError::CrossOriginResourcePolicy)
        );
        assert!(
            validate_response_policy(
                Some(&client),
                &same_site,
                ResponseDestination::Image,
                ["same-site".into()],
                [],
                [],
            )
            .is_ok()
        );
        assert_eq!(
            validate_response_policy(
                Some(&client),
                &cross_site,
                ResponseDestination::Image,
                ["same-site".into()],
                [],
                [],
            ),
            Err(ResponsePolicyError::CrossOriginResourcePolicy)
        );
    }

    #[test]
    fn malformed_or_repeated_corp_fails_closed() {
        let url = Url::parse("https://app.test/resource").unwrap();
        for values in [
            vec!["invalid".into()],
            vec!["same-origin".into(), "same-site".into()],
        ] {
            assert_eq!(
                validate_response_policy(
                    Some(&url),
                    &url,
                    ResponseDestination::Document,
                    values,
                    [],
                    [],
                ),
                Err(ResponsePolicyError::CrossOriginResourcePolicy)
            );
        }
    }

    #[test]
    fn nosniff_checks_script_worker_and_style_without_blocking_images_or_documents() {
        let url = Url::parse("https://app.test/resource").unwrap();
        for (destination, content_type) in [
            (
                ResponseDestination::Script,
                "application/javascript; charset=utf-8",
            ),
            (ResponseDestination::Worker, "text/javascript"),
            (ResponseDestination::Style, "text/css"),
        ] {
            assert!(
                validate_response_policy(
                    Some(&url),
                    &url,
                    destination,
                    [],
                    ["nosniff".into()],
                    [content_type.into()],
                )
                .is_ok()
            );
        }
        for destination in [ResponseDestination::Script, ResponseDestination::Style] {
            assert_eq!(
                validate_response_policy(
                    Some(&url),
                    &url,
                    destination,
                    [],
                    ["nosniff".into()],
                    ["text/plain".into()],
                ),
                Err(ResponsePolicyError::MimeType)
            );
        }
        for destination in [ResponseDestination::Image, ResponseDestination::Document] {
            assert!(validate_response_policy(
                Some(&url),
                &url,
                destination,
                [],
                ["nosniff".into()],
                [],
            )
            .is_ok());
        }
    }
}
