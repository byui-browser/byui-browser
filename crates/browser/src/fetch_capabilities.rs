//! Conservative browser-owned services used by the Fetch controller.

use net::{
    CachePartitionService, CookieService, Request, RequestDestination, RequestError, RequestMode,
    RequestPolicyService, ResponseInfo, ResponsePolicyService, ServiceWorkerDecision,
    ServiceWorkerService, Url,
};
use security::{
    Origin,
    permissions::{PermissionKind, PermissionPolicy},
};
use std::sync::{Arc, Mutex, RwLock};

use crate::{CookieStore, cookies::CookieRequest};

/// Browser identity and language preferences used for generated HTTP headers.
///
/// The profile is owned by the browser, rather than by individual Fetch
/// callers, so identity and language cannot be spoofed through caller-managed
/// request headers. `accept_language` must be a valid HTTP field value when a
/// request is sent; invalid configuration fails the fetch before transport.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BrowserFetchProfile {
    user_agent: String,
    accept_language: Option<String>,
}

impl BrowserFetchProfile {
    /// Creates a profile with `user_agent` and no `Accept-Language` header.
    pub fn new(user_agent: impl Into<String>) -> Self {
        Self {
            user_agent: user_agent.into(),
            accept_language: None,
        }
    }

    /// Adds the browser's ordered language preference field value.
    pub fn with_accept_language(mut self, accept_language: impl Into<String>) -> Self {
        self.accept_language = Some(accept_language.into());
        self
    }
}

impl Default for BrowserFetchProfile {
    /// Returns the browser's default identity and English language preferences.
    fn default() -> Self {
        Self::new("byui-browser/0.1").with_accept_language("en-US,en;q=0.9")
    }
}

/// Browser-owned Fetch policy defaults for the current composition slice.
///
/// The service permits requests and responses after the engine's own Fetch
/// validation. Cookie records are browser-owned, permission-gated, and
/// partitioned by this profile namespace plus the request's top-level site.
/// Service workers are not implemented by browser composition yet and always
/// continue on the network path. HTTP cache partitions combine a process-local
/// namespace with the request's network partition key; they are not durable
/// cache identities.
#[derive(Clone, Debug)]
pub struct BrowserFetchCapabilities {
    cache_partition_namespace: String,
    profile: BrowserFetchProfile,
    cookies: Arc<Mutex<CookieStore>>,
    permission_policy: Arc<RwLock<PermissionPolicy>>,
}

impl BrowserFetchCapabilities {
    /// Creates browser services using `cache_partition_namespace` to scope
    /// network-key-derived HTTP response and CORS-preflight cache partitions.
    pub fn new(cache_partition_namespace: impl Into<String>) -> Self {
        Self {
            cache_partition_namespace: cache_partition_namespace.into(),
            profile: BrowserFetchProfile::default(),
            cookies: Arc::new(Mutex::new(CookieStore::new())),
            permission_policy: Arc::new(RwLock::new(PermissionPolicy::new())),
        }
    }

    /// Replaces the browser identity and language profile used for per-hop
    /// generated request headers.
    #[must_use]
    pub fn with_profile(mut self, profile: BrowserFetchProfile) -> Self {
        self.profile = profile;
        self
    }

    /// Replaces the shared policy used for cookie decisions.
    ///
    /// The policy is shared so changes affect future requests without
    /// rebuilding the network controller.
    #[must_use]
    pub fn with_permission_policy(
        mut self,
        permission_policy: Arc<RwLock<PermissionPolicy>>,
    ) -> Self {
        self.permission_policy = permission_policy;
        self
    }

    /// Reuses browser-owned cookie state across controller recreation.
    ///
    /// Profile storage restores persistent [`crate::CookieRecord`] values into
    /// a [`CookieStore`] before passing it here. The shared store deliberately
    /// remains outside `net`, which receives only cookie header decisions.
    #[must_use]
    pub fn with_cookie_store(mut self, cookies: Arc<Mutex<CookieStore>>) -> Self {
        self.cookies = cookies;
        self
    }

    fn request_origin(&self, request: &Request) -> Option<Origin> {
        let url = request.environment().base_url.as_ref()?;
        let host = url.host_str()?;
        Some(Origin::new(url.scheme(), host, url.port()))
    }

    fn cookies_allowed(&self, request: &Request) -> bool {
        self.request_origin(request).is_some_and(|origin| {
            self.permission_policy
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .check(&origin, PermissionKind::Cookies)
                == security::permissions::PermissionState::Granted
        })
    }

    fn cookie_partition(&self, request: &Request) -> Option<String> {
        request
            .environment()
            .network_partition_key
            .as_ref()
            .map(|key| {
                format!(
                    "{}|{}",
                    self.cache_partition_namespace,
                    key.top_level_origin.as_str()
                )
            })
    }
}

impl Default for BrowserFetchCapabilities {
    /// Creates services for the browser's default process-local partition.
    fn default() -> Self {
        Self::new("browser-default")
    }
}

impl RequestPolicyService for BrowserFetchCapabilities {
    fn check_request(&self, _request: &Request) -> Result<(), RequestError> {
        Ok(())
    }

    fn generated_request_headers(
        &self,
        request: &Request,
        target: &Url,
    ) -> Result<net::Headers, RequestError> {
        let mut headers = net::Headers::generated_request_headers();
        headers.set_str("user-agent", &self.profile.user_agent)?;
        if let Some(accept_language) = &self.profile.accept_language {
            headers.set_str("accept-language", accept_language)?;
        }
        headers.set_str("sec-fetch-dest", fetch_destination(request.destination()))?;
        headers.set_str("sec-fetch-mode", fetch_mode(request.mode()))?;
        headers.set_str("sec-fetch-site", fetch_site(request, target)?)?;
        if request.mode() == RequestMode::Navigate && request.has_user_activation() {
            headers.set_str("sec-fetch-user", "?1")?;
        }
        Ok(headers)
    }
}

fn fetch_destination(destination: RequestDestination) -> &'static str {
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

fn fetch_mode(mode: RequestMode) -> &'static str {
    match mode {
        RequestMode::Navigate => "navigate",
        RequestMode::Cors => "cors",
        RequestMode::SameOrigin => "same-origin",
        RequestMode::NoCors => "no-cors",
    }
}

fn fetch_site(request: &Request, target: &Url) -> Result<&'static str, RequestError> {
    let Some(origin) = request.environment().origin.as_ref() else {
        return Ok("none");
    };
    let target_origin = net::Origin::from_url(target)?;
    if origin.is_same_origin(&target_origin) {
        Ok("same-origin")
    } else if origin.is_same_site_url(target) {
        Ok("same-site")
    } else {
        Ok("cross-site")
    }
}

impl ResponsePolicyService for BrowserFetchCapabilities {
    fn check_response(&self, _request: &Request, _info: &ResponseInfo) -> Result<(), RequestError> {
        Ok(())
    }
}

impl CookieService for BrowserFetchCapabilities {
    fn cookie_header(&self, request: &Request) -> Result<Option<String>, RequestError> {
        if !self.cookies_allowed(request) {
            return Ok(None);
        }
        let Some(partition) = self.cookie_partition(request) else {
            return Ok(None);
        };
        let Some(url) = net::Url::parse(request.active_url()).ok() else {
            return Ok(None);
        };
        let Some(host) = url.host_str() else {
            return Ok(None);
        };
        let same_site = request
            .environment()
            .network_partition_key
            .as_ref()
            .is_some_and(|key| key.top_level_origin.is_same_site_url(&url))
            && request
                .environment()
                .origin
                .as_ref()
                .is_some_and(|origin| origin.is_same_site_url(&url));
        let top_level_navigation = request.mode() == RequestMode::Navigate
            && request.destination() == RequestDestination::Document;
        let safe_method = matches!(
            request.method().as_str(),
            "GET" | "HEAD" | "OPTIONS" | "TRACE"
        );
        Ok(self
            .cookies
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .header_for(CookieRequest {
                partition: &partition,
                scheme: url.scheme(),
                host,
                path: url.path(),
                same_site,
                top_level_navigation,
                safe_method,
            }))
    }

    fn store_set_cookie(
        &self,
        request: &Request,
        values: &[net::HeaderValue],
    ) -> Result<(), RequestError> {
        if !self.cookies_allowed(request) {
            return Ok(());
        }
        let Some(partition) = self.cookie_partition(request) else {
            return Ok(());
        };
        let Some(url) = net::Url::parse(request.active_url()).ok() else {
            return Ok(());
        };
        let Some(host) = url.host_str() else {
            return Ok(());
        };
        let mut cookies = self
            .cookies
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cookies.store_response(&partition, url.scheme(), host, url.path(), values);
        Ok(())
    }
}

impl ServiceWorkerService for BrowserFetchCapabilities {
    fn service_worker(&self, _request: &Request) -> Result<ServiceWorkerDecision, RequestError> {
        Ok(ServiceWorkerDecision::Network)
    }
}

impl CachePartitionService for BrowserFetchCapabilities {
    fn cache_partition(&self, request: &Request) -> Result<String, RequestError> {
        Ok(request
            .environment()
            .network_partition_key
            .as_ref()
            .map(|key| {
                format!(
                    "{}|{}",
                    self.cache_partition_namespace,
                    key.top_level_origin.as_str()
                )
            })
            .unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use net::{FetchEnvironment, Url};
    use security::permissions::PermissionState;

    #[test]
    fn cache_partitions_follow_the_network_partition_key() {
        let capabilities = BrowserFetchCapabilities::default();
        let mut first = Request::get("https://resource.test/data");
        first.set_environment(
            FetchEnvironment::from_url(Url::parse("https://first.test/page").unwrap()).unwrap(),
        );
        let mut second = Request::get("https://resource.test/data");
        second.set_environment(
            FetchEnvironment::from_url(Url::parse("https://second.test/page").unwrap()).unwrap(),
        );

        assert_ne!(
            capabilities.cache_partition(&first).unwrap(),
            capabilities.cache_partition(&second).unwrap()
        );
    }

    #[test]
    fn missing_network_partition_key_disables_the_http_cache() {
        let capabilities = BrowserFetchCapabilities::default();

        assert_eq!(
            capabilities
                .cache_partition(&Request::get("https://resource.test/data"))
                .unwrap(),
            ""
        );
    }

    #[test]
    fn cookies_require_the_initiating_origin_permission() {
        let policy = Arc::new(RwLock::new(PermissionPolicy::new()));
        let capabilities =
            BrowserFetchCapabilities::new("test").with_permission_policy(policy.clone());
        let site = security::Origin::new("https", "site.test", None);
        let mut request = Request::get("https://site.test/data");
        request.set_environment(
            FetchEnvironment::from_url(Url::parse("https://site.test/").unwrap()).unwrap(),
        );
        capabilities
            .store_set_cookie(&request, &[net::HeaderValue::from_static("sid=one")])
            .unwrap();
        assert_eq!(capabilities.cookie_header(&request).unwrap(), None);

        policy.write().unwrap().grant(site, PermissionKind::Cookies);
        capabilities
            .store_set_cookie(&request, &[net::HeaderValue::from_static("sid=one")])
            .unwrap();
        assert_eq!(
            capabilities.cookie_header(&request).unwrap().as_deref(),
            Some("sid=one")
        );
        assert_eq!(
            PermissionState::Granted,
            policy.read().unwrap().check(
                &security::Origin::new("https", "site.test", None),
                PermissionKind::Cookies
            )
        );
    }

    #[test]
    fn shared_cookie_store_survives_controller_recreation_without_partition_leakage() {
        let policy = Arc::new(RwLock::new(PermissionPolicy::new()));
        let site = security::Origin::new("https", "site.test", None);
        let other_site = security::Origin::new("https", "other.test", None);
        policy.write().unwrap().grant(site, PermissionKind::Cookies);
        policy
            .write()
            .unwrap()
            .grant(other_site, PermissionKind::Cookies);
        let store = Arc::new(Mutex::new(CookieStore::new()));
        let first = BrowserFetchCapabilities::new("profile")
            .with_permission_policy(policy.clone())
            .with_cookie_store(store.clone());
        let mut request = Request::get("https://site.test/account/data");
        request.set_environment(
            FetchEnvironment::from_url(Url::parse("https://site.test/page").unwrap()).unwrap(),
        );
        first
            .store_set_cookie(
                &request,
                &[net::HeaderValue::from_static(
                    "sid=one; Path=/account; Secure",
                )],
            )
            .unwrap();

        let recreated = BrowserFetchCapabilities::new("profile")
            .with_permission_policy(policy)
            .with_cookie_store(store);
        assert_eq!(
            recreated.cookie_header(&request).unwrap().as_deref(),
            Some("sid=one")
        );

        let mut other_partition = request.try_clone().unwrap();
        other_partition.set_environment(
            FetchEnvironment::from_url(Url::parse("https://other.test/page").unwrap()).unwrap(),
        );
        assert_eq!(recreated.cookie_header(&other_partition).unwrap(), None);
    }

    #[test]
    fn profile_generates_identity_language_and_subresource_metadata() {
        let capabilities = BrowserFetchCapabilities::new("test").with_profile(
            BrowserFetchProfile::new("test-browser/7.0").with_accept_language("fr-CA,fr;q=0.8"),
        );
        let mut request = Request::get("https://cdn.example.test/app.js");
        request.set_environment(
            FetchEnvironment::from_url(Url::parse("https://app.example.test/page").unwrap())
                .unwrap(),
        );
        request.set_destination(RequestDestination::Script);

        let headers = capabilities
            .generated_request_headers(&request, &Url::parse(request.url()).unwrap())
            .unwrap();

        assert_eq!(
            headers.get("user-agent").as_deref(),
            Some("test-browser/7.0")
        );
        assert_eq!(
            headers.get("accept-language").as_deref(),
            Some("fr-CA,fr;q=0.8")
        );
        assert_eq!(headers.get("sec-fetch-dest").as_deref(), Some("script"));
        assert_eq!(headers.get("sec-fetch-mode").as_deref(), Some("cors"));
        assert_eq!(headers.get("sec-fetch-site").as_deref(), Some("same-site"));
        assert!(!headers.has("sec-fetch-user"));
    }

    #[test]
    fn metadata_is_recomputed_for_redirect_targets_and_user_navigations() {
        let capabilities = BrowserFetchCapabilities::default();
        let mut request = Request::get("https://first.test/document");
        request.set_environment(
            FetchEnvironment::from_url(Url::parse("https://first.test/page").unwrap()).unwrap(),
        );
        request.set_mode(RequestMode::Navigate).unwrap();
        request.set_destination(RequestDestination::Document);
        request.set_user_activation(true);

        let first = capabilities
            .generated_request_headers(
                &request,
                &Url::parse("https://first.test/document").unwrap(),
            )
            .unwrap();
        let redirected = capabilities
            .generated_request_headers(
                &request,
                &Url::parse("https://other.test/document").unwrap(),
            )
            .unwrap();

        assert_eq!(first.get("sec-fetch-site").as_deref(), Some("same-origin"));
        assert_eq!(
            redirected.get("sec-fetch-site").as_deref(),
            Some("cross-site")
        );
        for headers in [&first, &redirected] {
            assert_eq!(headers.get("sec-fetch-mode").as_deref(), Some("navigate"));
            assert_eq!(headers.get("sec-fetch-dest").as_deref(), Some("document"));
            assert_eq!(headers.get("sec-fetch-user").as_deref(), Some("?1"));
        }
    }
}
