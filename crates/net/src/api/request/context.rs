use url::Url;

use crate::api::error::RequestError;

use super::{NetworkPartitionKey, Origin};

/// Browser-owned security policy inherited by document subresources and scripts.
///
/// Callers must preserve this metadata across redirects and JavaScript fetches.
/// CSP source parsing belongs to the browser policy service; the network layer
/// only applies the explicit insecure-request upgrade before URL authorization.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DocumentPolicy {
    /// Final URL of the document that supplied this policy.
    pub document_url: Url,
    /// Enforced CSP policies, intersected rather than merged as source lists.
    pub content_security_policies: Vec<String>,
    /// Denies external HTTP(S) access, including local static documents.
    pub block_external_network: bool,
    /// Named Reporting API endpoints from the document response's
    /// `Reporting-Endpoints` header.
    ///
    /// The browser uses these only to resolve CSP `report-to` groups. Delivery
    /// of reports remains owned by the browser policy service.
    pub reporting_endpoints: Vec<(String, Url)>,
}

impl DocumentPolicy {
    /// Applies CSP `upgrade-insecure-requests` before per-hop authorization.
    ///
    /// HTTP becomes HTTPS; explicit port 80 becomes the HTTPS default. Other
    /// ports are retained. This also applies to redirects and never falls back
    /// to the insecure URL after a transport failure.
    #[must_use]
    pub fn upgrade_url(&self, mut target: Url) -> Url {
        let upgrade = self.content_security_policies.iter().any(|policy| {
            policy.split(';').any(|directive| {
                directive
                    .split_ascii_whitespace()
                    .next()
                    .is_some_and(|name| name.eq_ignore_ascii_case("upgrade-insecure-requests"))
            })
        });
        if upgrade && target.scheme() == "http" {
            let _ = target.set_scheme("https");
            if target.port() == Some(80) {
                let _ = target.set_port(None);
            }
        }
        target
    }
}

/// Client environment used to resolve URLs and derive request origin/referrer state.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FetchEnvironment {
    /// Base URL used to resolve relative request URLs.
    pub base_url: Option<Url>,
    /// Structured origin of the document or worker that initiated the request.
    pub origin: Option<Origin>,
    /// Environment URL used as the default referrer source.
    pub referrer: Option<Url>,
    /// Top-level site key used to partition cookies, caches, and connection state.
    pub network_partition_key: Option<NetworkPartitionKey>,
    /// Browser-owned document security policy; web request options cannot replace it.
    pub document_policy: Option<DocumentPolicy>,
}

impl FetchEnvironment {
    /// Builds an environment whose base URL, origin, and referrer come from one document URL.
    pub fn from_url(url: Url) -> Result<Self, RequestError> {
        let origin = Origin::from_url(&url)?;
        Ok(Self {
            base_url: Some(url.clone()),
            origin: Some(origin.clone()),
            referrer: Some(url),
            network_partition_key: Some(NetworkPartitionKey::new(origin)),
            document_policy: None,
        })
    }
}

/// Controls the browser context in which a request was initiated.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FetchContext {
    /// Environment state used by URL, origin, and referrer algorithms.
    pub environment: FetchEnvironment,
    /// Cross-origin mode used when making the request.
    pub mode: RequestMode,
    /// Whether credentials such as cookies may be included.
    pub credentials: CredentialsMode,
}

/// Controls how a request may cross origins.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum RequestMode {
    /// Used for provider-authorized local files or browser-authored GET document
    /// requests with matching destination, initiator, and client metadata.
    /// Setting mode alone does not authorize an HTTP navigation.
    Navigate,
    #[default]
    /// Apply CORS processing to the request and response.
    Cors,
    /// Permit the request only when it stays within the initiating origin.
    SameOrigin,
    /// Use the restricted no-CORS fetch behavior.
    NoCors,
}
/// Controls whether credentials may be sent with a request.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum CredentialsMode {
    /// Never send credentials.
    Omit,
    #[default]
    /// Send credentials only for same-origin requests.
    SameOrigin,
    /// Permit credentials for cross-origin requests when policy allows them.
    Include,
}
/// Controls how redirects are exposed to the caller.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RedirectMode {
    #[default]
    /// Follow HTTP redirects, subject to Fetch's redirect policy.
    Follow,
    /// Fail when the response would redirect.
    Error,
    /// Return a filtered manual-redirect response.
    Manual,
}
/// Controls which process-local cache behavior a request selects.
///
/// This is a documented HTTP cache subset. It implements the Fetch cache-mode
/// selection rules while leaving durable browser cache storage to the embedding
/// layer.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CacheMode {
    #[default]
    /// Use the normal HTTP cache algorithm.
    Default,
    /// Skip the cache and do not store the response.
    ///
    /// Network attempts add `Pragma: no-cache` and `Cache-Control: no-cache`
    /// when the caller did not already provide those fields.
    NoStore,
    /// Skip an existing cached response, send reload directives when absent,
    /// and permit the new response to be cached.
    ///
    /// Network attempts add `Pragma: no-cache` and `Cache-Control: no-cache`
    /// only when the caller did not already provide the respective field.
    Reload,
    /// Revalidate a cached response before using it.
    ///
    /// Network attempts add `Cache-Control: max-age=0` only when the caller
    /// did not already provide a `Cache-Control` field.
    NoCache,
    /// Use a cached response when available, even if stale.
    ForceCache,
    /// Return a cached response or fail without making a network request.
    ///
    /// This mode requires [`RequestMode::SameOrigin`].
    OnlyIfCached,
}
/// The destination type associated with a fetch.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RequestDestination {
    #[default]
    /// No destination was supplied.
    Empty,
    /// A document navigation.
    Document,
    /// An image resource.
    Image,
    /// A script resource.
    Script,
    /// A stylesheet resource.
    Style,
    /// A font resource.
    Font,
    /// A JSON resource.
    Json,
    /// A text resource.
    Text,
    /// A worker resource.
    Worker,
    /// An audio resource.
    Audio,
    /// A video resource.
    Video,
}
/// Controls the referrer sent with a request.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum Referrer {
    /// Do not send a referrer.
    NoReferrer,
    #[default]
    /// Derive the referrer from the client environment.
    Client,
    /// Send this explicit referrer URL.
    Url(Url),
}
/// Controls referrer reduction across origins.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ReferrerPolicy {
    #[default]
    /// Use the user agent default policy.
    Empty,
    /// Send no referrer.
    NoReferrer,
    /// Send the full referrer except on HTTPS-to-HTTP downgrades.
    NoReferrerWhenDowngrade,
    /// Send only the origin.
    Origin,
    /// Send the full URL same-origin and only the origin cross-origin.
    OriginWhenCrossOrigin,
    /// Send a referrer only for same-origin requests.
    SameOrigin,
    /// Send only the origin, except on downgrades.
    StrictOrigin,
    /// Send the full URL same-origin and the origin cross-origin, except on downgrades.
    StrictOriginWhenCrossOrigin,
    /// Send the full URL.
    UnsafeUrl,
}
/// Controls whether matching service workers may intercept a request.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ServiceWorkersMode {
    #[default]
    /// Ask the browser-owned provider whether a worker matches.
    /// Interception currently fails closed until worker responses are supported.
    All,
    /// Bypass service workers for this request.
    None,
}
/// The source that initiated a request.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum InitiatorType {
    #[default]
    /// No initiator type was supplied.
    Other,
    /// JavaScript `fetch()`.
    Fetch,
    /// A document navigation.
    Document,
    /// A stylesheet or CSS resource.
    Css,
    /// An image resource.
    Image,
    /// A script resource.
    Script,
}
