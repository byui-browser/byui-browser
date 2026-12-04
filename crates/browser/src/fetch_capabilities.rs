//! Conservative browser-owned services used by the Fetch controller.

use net::{
    CachePartitionService, CookieService, Request, RequestError, RequestPolicyService,
    ResponseInfo, ResponsePolicyService, ServiceWorkerDecision, ServiceWorkerService,
};
use security::{
    CookieAccess, CookieJar, CookieRequest, Origin,
    permissions::{PermissionKind, PermissionPolicy},
};
use std::{
    sync::{Arc, Mutex, RwLock},
    time::SystemTime,
};

/// Browser-owned Fetch policy defaults for the current composition slice.
///
/// After the engine's own Fetch validation, this service enforces the browser's
/// documented document-policy subset on requests and responses. Cookies are
/// validated by security using browser-owned request
/// context and the current permission policy. Service workers continue on the
/// network path. HTTP cache partitions combine a
/// process-local namespace with the request's network partition key; they are
/// not durable cache identities.
#[derive(Clone, Debug)]
pub struct BrowserFetchCapabilities {
    cache_partition_namespace: String,
    cookies: Arc<Mutex<CookieJar>>,
    permission_policy: Arc<RwLock<PermissionPolicy>>,
}

impl BrowserFetchCapabilities {
    /// Creates browser services using `cache_partition_namespace` to scope
    /// network-key-derived HTTP response and CORS-preflight cache partitions.
    pub fn new(cache_partition_namespace: impl Into<String>) -> Self {
        Self {
            cache_partition_namespace: cache_partition_namespace.into(),
            cookies: Arc::new(Mutex::new(CookieJar::new())),
            permission_policy: Arc::new(RwLock::new(PermissionPolicy::new())),
        }
    }

    /// Creates browser services backed by `permission_policy` for cookie
    /// decisions. The policy is shared so permission changes affect future
    /// requests without rebuilding the network controller.
    pub fn with_permission_policy(
        cache_partition_namespace: impl Into<String>,
        permission_policy: Arc<RwLock<PermissionPolicy>>,
    ) -> Self {
        Self {
            cache_partition_namespace: cache_partition_namespace.into(),
            cookies: Arc::new(Mutex::new(CookieJar::new())),
            permission_policy,
        }
    }

    /// Shares the browser session's cookie jar across independent controllers.
    ///
    /// Use the same jar and policy for loading documents and executing scripts.
    /// Standalone constructors intentionally create isolated jars.
    pub fn with_cookie_jar(
        cache_partition_namespace: impl Into<String>,
        permission_policy: Arc<RwLock<PermissionPolicy>>,
        cookies: Arc<Mutex<CookieJar>>,
    ) -> Self {
        Self {
            cache_partition_namespace: cache_partition_namespace.into(),
            permission_policy,
            cookies,
        }
    }

    fn with_cookie_request<T>(
        &self,
        request: &Request,
        action: impl FnOnce(&CookieRequest<'_>) -> T,
    ) -> Option<T> {
        let url = net::Url::parse(request.active_url()).ok()?;
        if !matches!(url.scheme(), "http" | "https") {
            return None;
        }
        let environment = request.environment();
        let origin = environment.origin.as_ref()?;
        let client = net::Url::parse(&origin.as_str()).ok()?;
        // Do not infer authority from a mutable base URL or an opaque origin.
        if !environment.base_url.as_ref().is_some_and(|base| {
            net::Origin::from_url(base).is_ok_and(|base_origin| base_origin.is_same_origin(origin))
        }) {
            return None;
        }
        let same_origin =
            net::Origin::from_url(&url).is_ok_and(|target| target.is_same_origin(origin));
        match request.credentials_mode() {
            net::CredentialsMode::Omit => return None,
            net::CredentialsMode::SameOrigin
                if !same_origin
                    || request.url_list().iter().any(|hop| {
                        !net::Origin::from_url(hop).is_ok_and(|hop| hop.is_same_origin(origin))
                    }) =>
            {
                return None;
            }
            _ => {}
        }
        let target = Origin::new(url.scheme(), url.host_str()?, url.port());
        let initiator = Origin::new(client.scheme(), client.host_str()?, client.port());
        let policy = self.permission_policy.read().ok()?;
        let granted = |origin: &Origin| {
            policy.check(origin, PermissionKind::Cookies)
                == security::permissions::PermissionState::Granted
        };
        // Navigation is authorized by the destination's preference. Embedded
        // requests also need the initiating document's permission.
        let navigation = request.is_document_navigation();
        if !granted(&target) || (!navigation && !granted(&initiator)) {
            return None;
        }
        let top_level = environment
            .network_partition_key
            .as_ref()
            .and_then(|key| net::Url::parse(&key.top_level_origin.as_str()).ok());
        let site = top_level
            .as_ref()
            .filter(|top| security::cookies::same_site(top, &client))
            .map(|_| &client);
        let context = CookieRequest {
            url: &url,
            site_for_cookies: site,
            redirect_chain: request.url_list(),
            top_level_navigation: navigation,
            safe_method: matches!(
                request.method().as_str(),
                "GET" | "HEAD" | "OPTIONS" | "TRACE"
            ),
            access: CookieAccess::Http,
        };
        Some(action(&context))
    }
}

impl Default for BrowserFetchCapabilities {
    /// Creates services for the browser's default process-local partition.
    fn default() -> Self {
        Self::new("browser-default")
    }
}

impl RequestPolicyService for BrowserFetchCapabilities {
    fn check_request(&self, request: &Request) -> Result<(), RequestError> {
        crate::document_policy::check_request(request)
    }
}

impl ResponsePolicyService for BrowserFetchCapabilities {
    fn check_response(&self, request: &Request, info: &ResponseInfo) -> Result<(), RequestError> {
        crate::document_policy::check_response(request, info)
    }
}

impl CookieService for BrowserFetchCapabilities {
    fn cookie_header(&self, request: &Request) -> Result<Option<String>, RequestError> {
        Ok(self
            .with_cookie_request(request, |context| {
                self.cookies
                    .lock()
                    .ok()?
                    .header_for_request(context, SystemTime::now())
            })
            .flatten())
    }

    fn store_set_cookie(
        &self,
        request: &Request,
        values: &[net::HeaderValue],
    ) -> Result<(), RequestError> {
        self.with_cookie_request(request, |context| {
            let Ok(mut jar) = self.cookies.lock() else {
                return;
            };
            let now = SystemTime::now();
            for value in values {
                if let Ok(value) = value.to_str() {
                    // An invalid cookie is ignored independently; it must not
                    // fail the page or prevent other Set-Cookie values.
                    let _ = jar.store_set_cookie(context, value, now);
                }
            }
        });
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
    fn cross_site_credentials_respect_samesite_top_level_context_and_both_permissions() {
        let policy = Arc::new(RwLock::new(PermissionPolicy::new()));
        let capabilities = BrowserFetchCapabilities::with_permission_policy("test", policy.clone());
        let site = Origin::new("https", "site.test", None);
        let external = Origin::new("https", "external.test", None);
        policy
            .write()
            .unwrap()
            .grant(site.clone(), PermissionKind::Cookies);
        policy
            .write()
            .unwrap()
            .grant(external.clone(), PermissionKind::Cookies);
        let mut first_party = Request::get("https://site.test/");
        first_party.set_environment(
            FetchEnvironment::from_url(Url::parse("https://site.test/").unwrap()).unwrap(),
        );
        capabilities
            .store_set_cookie(
                &first_party,
                &[
                    net::HeaderValue::from_static("strict=one; SameSite=Strict"),
                    net::HeaderValue::from_static("lax=two"),
                    net::HeaderValue::from_static("third=three; SameSite=None; Secure"),
                    net::HeaderValue::from_static("injected=bad; Domain=external.test"),
                ],
            )
            .unwrap();
        let mut embedded = Request::get("https://site.test/");
        embedded.set_environment(
            FetchEnvironment::from_url(Url::parse("https://external.test/").unwrap()).unwrap(),
        );
        embedded.set_credentials_mode(net::CredentialsMode::Include);
        assert_eq!(
            capabilities.cookie_header(&embedded).unwrap().as_deref(),
            Some("third=three")
        );
        capabilities
            .store_set_cookie(
                &embedded,
                &[net::HeaderValue::from_static(
                    "strict=changed; SameSite=Strict",
                )],
            )
            .unwrap();
        assert_eq!(
            capabilities.cookie_header(&first_party).unwrap().as_deref(),
            Some("strict=one; lax=two; third=three")
        );
        policy
            .write()
            .unwrap()
            .deny(site.clone(), PermissionKind::Cookies);
        assert_eq!(capabilities.cookie_header(&embedded).unwrap(), None);
        policy.write().unwrap().grant(site, PermissionKind::Cookies);
        policy
            .write()
            .unwrap()
            .deny(external, PermissionKind::Cookies);
        assert_eq!(capabilities.cookie_header(&embedded).unwrap(), None);

        // A same-origin request inside a cross-site top-level context still
        // cannot send Strict or Lax cookies.
        let mut environment = first_party.environment().clone();
        environment.network_partition_key = Some(net::NetworkPartitionKey::new(
            net::Origin::parse("https://external.test").unwrap(),
        ));
        first_party.set_environment(environment);
        assert_eq!(
            capabilities.cookie_header(&first_party).unwrap().as_deref(),
            Some("third=three")
        );
    }

    #[test]
    fn missing_or_inconsistent_identity_and_omitted_credentials_fail_closed() {
        let policy = Arc::new(RwLock::new(PermissionPolicy::new()));
        policy.write().unwrap().grant(
            Origin::new("https", "site.test", None),
            PermissionKind::Cookies,
        );
        let capabilities = BrowserFetchCapabilities::with_permission_policy("test", policy);
        let mut request = Request::get("https://site.test/");
        capabilities
            .store_set_cookie(&request, &[net::HeaderValue::from_static("sid=blocked")])
            .unwrap();
        request.set_environment(
            FetchEnvironment::from_url(Url::parse("https://site.test/").unwrap()).unwrap(),
        );
        assert_eq!(capabilities.cookie_header(&request).unwrap(), None);
        request.set_credentials_mode(net::CredentialsMode::Omit);
        capabilities
            .store_set_cookie(&request, &[net::HeaderValue::from_static("sid=blocked")])
            .unwrap();
        request.set_credentials_mode(net::CredentialsMode::SameOrigin);
        assert_eq!(capabilities.cookie_header(&request).unwrap(), None);
        capabilities
            .store_set_cookie(&request, &[net::HeaderValue::from_static("sid=one")])
            .unwrap();
        let mut inconsistent = request.environment().clone();
        inconsistent.origin = Some(net::Origin::opaque());
        request.set_environment(inconsistent);
        assert_eq!(capabilities.cookie_header(&request).unwrap(), None);
    }

    #[test]
    fn cookie_denial_blocks_existing_reads_and_future_writes_until_granted() {
        let runtime = crate::BrowserRuntime::in_memory();
        let capabilities =
            BrowserFetchCapabilities::with_permission_policy("test", runtime.permission_policy());
        let site = Origin::new("https", "site.test", None);
        let mut request = Request::get("https://site.test/data");
        request.set_environment(
            FetchEnvironment::from_url(Url::parse("https://site.test/").unwrap()).unwrap(),
        );
        runtime.grant_permission(site.clone(), PermissionKind::Cookies);
        capabilities
            .store_set_cookie(&request, &[net::HeaderValue::from_static("sid=original")])
            .unwrap();
        runtime.deny_permission(site.clone(), PermissionKind::Cookies);
        assert_eq!(capabilities.cookie_header(&request).unwrap(), None);
        capabilities
            .store_set_cookie(&request, &[net::HeaderValue::from_static("sid=blocked")])
            .unwrap();
        runtime.grant_permission(site.clone(), PermissionKind::Cookies);
        assert_eq!(
            capabilities.cookie_header(&request).unwrap().as_deref(),
            Some("sid=original")
        );
        runtime.revoke_permission(&site, PermissionKind::Cookies);
        assert_eq!(capabilities.cookie_header(&request).unwrap(), None);
        runtime.reset_permission(&site, PermissionKind::Cookies);
        assert_eq!(capabilities.cookie_header(&request).unwrap(), None);
    }

    #[test]
    fn cookies_require_the_initiating_origin_permission() {
        let policy = Arc::new(RwLock::new(PermissionPolicy::new()));
        let capabilities = BrowserFetchCapabilities::with_permission_policy("test", policy.clone());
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
}
