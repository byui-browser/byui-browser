//! Browser-owned request security policy primitives.
//!
//! This module deliberately models only the request-time rules currently used
//! by the browser Fetch integration: CSP `connect-src` and blocking active
//! mixed content. CSP parsing, response-delivered policy installation, URL
//! upgrading, and response policy are owned by later slices.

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
}
