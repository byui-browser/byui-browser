//! Conservative browser-owned services used by the Fetch controller.

use net::{
    CachePartitionService, CookieService, InitiatorType, Request, RequestDestination, RequestError,
    RequestPolicyService, ResponseInfo, ResponsePolicyService, ServiceWorkerDecision,
    ServiceWorkerRefusal, ServiceWorkerResponse, ServiceWorkerService, Url,
};
use security::{
    CookieAccess, CookieJar, CookieRequest, Origin,
    fetch_policy::{
        ContentSecurityPolicy, ResponseDestination, ResponsePolicyError,
        blocks_active_mixed_content, validate_response_policy,
    },
    permissions::PermissionPolicy,
};
use std::{
    sync::{Arc, Mutex, RwLock},
    time::SystemTime,
};
use storage::NetworkPartitionStore;

/// A browser-owned active worker capable of answering one intercepted Fetch.
///
/// Implementations own worker execution and must return only the
/// transport-neutral [`ServiceWorkerResponse`] handoff. A refusal fails the
/// Fetch before HTTP cache, cookies, or transport work begins.
pub trait BrowserServiceWorker: Send + Sync {
    /// Produces the response for a request matched to this worker's scope.
    fn respond(&self, request: &Request) -> Result<ServiceWorkerResponse, ServiceWorkerRefusal>;
}

/// Identifier assigned to one registration in a [`BrowserServiceWorkerStore`].
pub type ServiceWorkerRegistrationId = u64;

/// Reason a browser-owned service-worker registration was rejected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ServiceWorkerRegistrationError {
    /// The scope is not an HTTP(S) URL.
    UnsupportedScope,
    /// The registration partition has an opaque top-level origin.
    OpaquePartition,
}

#[derive(Clone)]
struct ServiceWorkerRegistration {
    id: ServiceWorkerRegistrationId,
    scope: Url,
    top_level_site: net::Origin,
    worker: Arc<dyn BrowserServiceWorker>,
    active: bool,
}

/// In-memory browser-owned service-worker registrations for one profile.
///
/// Registrations are isolated by this store's profile namespace and by the
/// request's top-level-site partition. They are intentionally session-only:
/// persistence, script installation, and worker lifecycle scheduling remain
/// browser/storage responsibilities outside this Fetch boundary.
#[derive(Clone)]
pub struct BrowserServiceWorkerStore {
    profile_namespace: Arc<str>,
    registrations: Arc<Mutex<Vec<ServiceWorkerRegistration>>>,
    next_id: Arc<Mutex<ServiceWorkerRegistrationId>>,
}

impl std::fmt::Debug for BrowserServiceWorkerStore {
    /// Formats store identity without exposing registered worker code.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserServiceWorkerStore")
            .field("profile_namespace", &self.profile_namespace)
            .finish_non_exhaustive()
    }
}

impl BrowserServiceWorkerStore {
    /// Creates an empty registration store for one browser profile namespace.
    pub fn new(profile_namespace: impl Into<String>) -> Self {
        Self {
            profile_namespace: Arc::from(profile_namespace.into()),
            registrations: Arc::new(Mutex::new(Vec::new())),
            next_id: Arc::new(Mutex::new(1)),
        }
    }

    /// Registers an active worker for `scope` and one top-level-site partition.
    ///
    /// When scopes overlap, the longest matching path wins. Removing or
    /// deactivating a registration affects future requests only.
    pub fn register(
        &self,
        scope: Url,
        top_level_site: net::Origin,
        worker: Arc<dyn BrowserServiceWorker>,
    ) -> Result<ServiceWorkerRegistrationId, ServiceWorkerRegistrationError> {
        if !matches!(scope.scheme(), "http" | "https") {
            return Err(ServiceWorkerRegistrationError::UnsupportedScope);
        }
        if top_level_site.is_opaque() {
            return Err(ServiceWorkerRegistrationError::OpaquePartition);
        }
        let mut next_id = self
            .next_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let id = *next_id;
        *next_id += 1;
        self.registrations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(ServiceWorkerRegistration {
                id,
                scope,
                top_level_site,
                worker,
                active: true,
            });
        Ok(id)
    }

    /// Activates or deactivates a registration without removing its scope.
    /// Returns `false` when no registration has `id`.
    pub fn set_active(&self, id: ServiceWorkerRegistrationId, active: bool) -> bool {
        let mut registrations = self
            .registrations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(registration) = registrations.iter_mut().find(|entry| entry.id == id) else {
            return false;
        };
        registration.active = active;
        true
    }

    /// Removes a registration and returns whether it was present.
    pub fn remove(&self, id: ServiceWorkerRegistrationId) -> bool {
        let mut registrations = self
            .registrations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let before = registrations.len();
        registrations.retain(|entry| entry.id != id);
        before != registrations.len()
    }

    fn decision(&self, request: &Request) -> ServiceWorkerDecision {
        let Some(partition) = request.environment().network_partition_key.as_ref() else {
            return ServiceWorkerDecision::Network;
        };
        let Ok(url) = Url::parse(request.active_url()) else {
            return ServiceWorkerDecision::Network;
        };
        let Ok(target_origin) = net::Origin::from_url(&url) else {
            return ServiceWorkerDecision::Network;
        };
        let worker = self
            .registrations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .filter(|entry| {
                entry.active
                    && entry.top_level_site == partition.top_level_origin
                    && net::Origin::from_url(&entry.scope)
                        .is_ok_and(|origin| origin.is_same_origin(&target_origin))
                    && scope_matches(&entry.scope, &url)
            })
            .max_by_key(|entry| entry.scope.path().len())
            .map(|registration| Arc::clone(&registration.worker));
        match worker {
            Some(worker) => match worker.respond(request) {
                Ok(response) => ServiceWorkerDecision::Response(Box::new(response)),
                Err(refusal) => ServiceWorkerDecision::Refused(refusal),
            },
            None => ServiceWorkerDecision::Network,
        }
    }
}

fn scope_matches(scope: &Url, target: &Url) -> bool {
    let scope_path = scope.path();
    let target_path = target.path();
    target_path == scope_path
        || (target_path.starts_with(scope_path)
            && (scope_path.ends_with('/')
                || target_path
                    .as_bytes()
                    .get(scope_path.len())
                    .is_some_and(|byte| *byte == b'/')))
}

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
    /// Returns the browser's Chrome-compatible identity
    /// ([`common::USER_AGENT`]) and the user's language preference from the
    /// environment ([`common::locale::user_accept_language`]).
    ///
    /// The identity must be the full Chrome-compatible string: these
    /// generated headers replace the transport's default `User-Agent`, and a
    /// bare product token such as `byui-browser/0.1` makes sites like Google
    /// serve their legacy "basic HTML" pages.
    fn default() -> Self {
        Self::new(common::USER_AGENT).with_accept_language(common::locale::user_accept_language())
    }
}

/// Browser-owned Fetch policy defaults for the current composition slice.
///
/// The service enforces its configured CSP `connect-src` policy and blocks
/// active mixed content before the engine begins browser capability work.
/// Cookies are validated by security using browser-owned request context and
/// the current permission policy. Service workers use the session-owned
/// registration store when a matching active worker exists. HTTP cache partitions use
/// durable opaque browser/storage identities selected from the request's
/// network partition key. Storage failures withhold the identity, keeping the
/// Fetch engine on its existing `no-store` path.
#[derive(Clone, Debug)]
pub struct BrowserFetchCapabilities {
    profile_namespace: String,
    network_partitions: Option<NetworkPartitionStore>,
    profile: BrowserFetchProfile,
    cookies: Arc<Mutex<CookieJar>>,
    permission_policy: Arc<RwLock<PermissionPolicy>>,
    request_security_policy: Arc<RwLock<ContentSecurityPolicy>>,
    service_workers: BrowserServiceWorkerStore,
}

impl BrowserFetchCapabilities {
    /// Creates browser services for one profile namespace.
    ///
    /// This standalone constructor uses an in-memory partition store. Browser
    /// runtimes install a persistent store with [`Self::with_network_partition_store`].
    pub fn new(profile_namespace: impl Into<String>) -> Self {
        let profile_namespace = profile_namespace.into();
        Self {
            service_workers: BrowserServiceWorkerStore::new(profile_namespace.clone()),
            profile_namespace,
            network_partitions: Some(NetworkPartitionStore::in_memory()),
            profile: BrowserFetchProfile::default(),
            cookies: Arc::new(Mutex::new(CookieJar::new())),
            permission_policy: Arc::new(RwLock::new(PermissionPolicy::new())),
            request_security_policy: Arc::new(RwLock::new(ContentSecurityPolicy::default())),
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

    /// Replaces the browser-owned request security policy shared by future Fetches.
    ///
    /// The supported request-policy subset enforces CSP `connect-src` and
    /// blocks active mixed content (scripts, styles, and workers). The same
    /// browser-owned policy boundary evaluates CORP and MIME/nosniff before a
    /// response becomes visible. Policy parsing and response-delivered policy
    /// installation remain outside this partial slice.
    #[must_use]
    pub fn with_request_security_policy(
        mut self,
        request_security_policy: Arc<RwLock<ContentSecurityPolicy>>,
    ) -> Self {
        self.request_security_policy = request_security_policy;
        self
    }

    /// Replaces the session's browser-owned service-worker registration store.
    #[must_use]
    pub fn with_service_worker_store(mut self, service_workers: BrowserServiceWorkerStore) -> Self {
        self.service_workers = service_workers;
        self
    }

    /// Replaces the browser/storage-owned durable partition store.
    ///
    /// The store supplies opaque identities to HTTP response and CORS-preflight
    /// caches. Omit it with [`Self::without_network_partition_store`] when
    /// storage is unavailable; affected requests then use Fetch `no-store` behavior.
    #[must_use]
    pub fn with_network_partition_store(mut self, store: NetworkPartitionStore) -> Self {
        self.network_partitions = Some(store);
        self
    }

    /// Disables cache partition selection when durable storage is unavailable.
    ///
    /// This fails closed for browser cache state: the engine receives no
    /// partition and changes eligible HTTP requests to `no-store`.
    #[must_use]
    pub fn without_network_partition_store(mut self) -> Self {
        self.network_partitions = None;
        self
    }

    /// Shares the browser session's cookie jar across independent controllers.
    ///
    /// Use the same jar and policy for loading documents and executing scripts.
    /// Standalone constructors intentionally create isolated jars.
    pub fn with_cookie_jar(
        profile_namespace: impl Into<String>,
        permission_policy: Arc<RwLock<PermissionPolicy>>,
        cookies: Arc<Mutex<CookieJar>>,
    ) -> Self {
        let profile_namespace = profile_namespace.into();
        Self {
            service_workers: BrowserServiceWorkerStore::new(profile_namespace.clone()),
            profile_namespace,
            network_partitions: Some(NetworkPartitionStore::in_memory()),
            profile: BrowserFetchProfile::default(),
            permission_policy,
            request_security_policy: Arc::new(RwLock::new(ContentSecurityPolicy::default())),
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
        let granted = |origin: &Origin| crate::cookies_allowed(&policy, origin);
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
    /// Creates services for the browser's default in-memory profile.
    fn default() -> Self {
        Self::new("browser-default")
    }
}

impl RequestPolicyService for BrowserFetchCapabilities {
    fn upgrade_insecure_request(
        &self,
        request: &Request,
        target: &Url,
    ) -> Result<Option<Url>, RequestError> {
        let client = request
            .environment()
            .origin
            .as_ref()
            .and_then(|origin| Url::parse(&origin.as_str()).ok());
        let policy = self
            .request_security_policy
            .read()
            .map_err(|_| RequestError::ContentSecurityPolicyDenied)?;
        Ok(policy.upgrade_insecure_request(
            client.as_ref(),
            target,
            request.is_document_navigation(),
        ))
    }

    fn check_request(&self, request: &Request) -> Result<(), RequestError> {
        let target = Url::parse(request.active_url())
            .map_err(|_| RequestError::InvalidUrl(request.active_url().to_owned()))?;
        if !matches!(target.scheme(), "http" | "https") {
            return Ok(());
        }
        let client = request
            .environment()
            .origin
            .as_ref()
            .and_then(|origin| Url::parse(&origin.as_str()).ok());
        let policy = self
            .request_security_policy
            .read()
            .map_err(|_| RequestError::ContentSecurityPolicyDenied)?;
        // CSP `connect-src` governs script-initiated connection fetches, not
        // document navigation or declarative subresource loading. Those use
        // their respective CSP directives, which are outside this slice.
        if request.initiator() == InitiatorType::Fetch
            && !policy.allows_connect(client.as_ref(), &target)
        {
            return Err(RequestError::ContentSecurityPolicyDenied);
        }
        if blocks_active_mixed_content(
            client.as_ref(),
            &target,
            matches!(
                request.destination(),
                RequestDestination::Script | RequestDestination::Style | RequestDestination::Worker
            ),
        ) {
            return Err(RequestError::MixedContentBlocked);
        }
        crate::document_policy::check_request(request)
    }

    fn generated_request_headers(
        &self,
        request: &Request,
        target: &Url,
    ) -> Result<net::Headers, RequestError> {
        // Chrome-equivalent request identity: User-Agent and Accept-Language
        // from the profile, then the low-entropy client hints, navigation
        // upgrade signal, and Fetch Metadata that net computes per hop.
        let mut headers = net::Headers::generated_request_headers();
        headers.set_str("user-agent", &self.profile.user_agent)?;
        if let Some(accept_language) = &self.profile.accept_language {
            headers.set_str("accept-language", accept_language)?;
        }
        let metadata = net::fetch_metadata::request_headers(request, target)?;
        for (name, value) in metadata.iter() {
            headers.set_str(name.as_str(), &value)?;
        }
        Ok(headers)
    }
}

impl ResponsePolicyService for BrowserFetchCapabilities {
    fn check_response(&self, request: &Request, info: &ResponseInfo) -> Result<(), RequestError> {
        let response_url = Url::parse(&info.url).map_err(|_| {
            RequestError::InvalidResponse("response policy received invalid URL".into())
        })?;
        let client = request
            .environment()
            .origin
            .as_ref()
            .and_then(|origin| Url::parse(&origin.as_str()).ok());
        validate_response_policy(
            client.as_ref(),
            &response_url,
            response_destination(request.destination()),
            info.headers.values("cross-origin-resource-policy"),
            info.headers.values("x-content-type-options"),
            info.headers.values("content-type"),
        )
        .map_err(|error| match error {
            ResponsePolicyError::CrossOriginResourcePolicy => {
                RequestError::CrossOriginResourcePolicyDenied
            }
            ResponsePolicyError::MimeType => RequestError::MimeTypeBlocked,
        })?;
        crate::document_policy::check_response(request, info)
    }
}

fn response_destination(destination: RequestDestination) -> ResponseDestination {
    match destination {
        RequestDestination::Document => ResponseDestination::Document,
        RequestDestination::Image => ResponseDestination::Image,
        RequestDestination::Script => ResponseDestination::Script,
        RequestDestination::Style => ResponseDestination::Style,
        RequestDestination::Worker => ResponseDestination::Worker,
        RequestDestination::Empty
        | RequestDestination::Font
        | RequestDestination::Json
        | RequestDestination::Text
        | RequestDestination::Audio
        | RequestDestination::Video => ResponseDestination::Other,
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
        Ok(self.service_workers.decision(_request))
    }
}

impl CachePartitionService for BrowserFetchCapabilities {
    fn cache_partition(&self, request: &Request) -> Result<String, RequestError> {
        let Some(store) = &self.network_partitions else {
            return Ok(String::new());
        };
        let Some(key) = request.environment().network_partition_key.as_ref() else {
            return Ok(String::new());
        };
        match store.partition_id(&self.profile_namespace, &key.top_level_origin.as_str()) {
            Ok(partition) => Ok(partition),
            Err(error) => {
                log::warn!("network partition storage unavailable: {error}");
                Ok(String::new())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use net::{FetchEnvironment, Headers, RequestMode, ResponseType, Url};
    use security::fetch_policy::ConnectSource;
    use security::permissions::PermissionKind;
    use security::permissions::PermissionState;

    struct OfflineWorker;

    impl BrowserServiceWorker for OfflineWorker {
        fn respond(
            &self,
            _request: &Request,
        ) -> Result<ServiceWorkerResponse, ServiceWorkerRefusal> {
            Ok(ServiceWorkerResponse {
                url: Url::parse("https://app.test/app/offline").unwrap(),
                status: 200,
                status_text: None,
                headers: vec![(
                    "content-type".parse().unwrap(),
                    "text/plain".parse().unwrap(),
                )],
                media_type: Some("text/plain".parse().unwrap()),
                origin: net::Origin::parse("https://app.test").unwrap(),
                body: net::SchemeBody::Bytes(b"offline".to_vec()),
            })
        }
    }

    #[test]
    fn service_workers_match_the_longest_scope_in_their_partition_and_lifecycle() {
        let store = BrowserServiceWorkerStore::new("test");
        let partition = net::Origin::parse("https://shell.test").unwrap();
        let registration = store
            .register(
                Url::parse("https://app.test/app/").unwrap(),
                partition.clone(),
                Arc::new(OfflineWorker),
            )
            .unwrap();
        let mut request = Request::get("https://app.test/app/offline");
        let mut environment =
            FetchEnvironment::from_url(Url::parse("https://shell.test/page").unwrap()).unwrap();
        environment.network_partition_key = Some(net::NetworkPartitionKey::new(partition));
        request.set_environment(environment);

        assert!(matches!(
            store.decision(&request),
            ServiceWorkerDecision::Response(_)
        ));
        assert!(store.set_active(registration, false));
        assert!(matches!(
            store.decision(&request),
            ServiceWorkerDecision::Network
        ));
        assert!(store.set_active(registration, true));
        assert!(store.remove(registration));
        assert!(matches!(
            store.decision(&request),
            ServiceWorkerDecision::Network
        ));
    }

    #[test]
    fn service_workers_do_not_cross_scope_or_top_level_partitions() {
        let store = BrowserServiceWorkerStore::new("test");
        store
            .register(
                Url::parse("https://app.test/app").unwrap(),
                net::Origin::parse("https://shell.test").unwrap(),
                Arc::new(OfflineWorker),
            )
            .unwrap();
        let mut request = Request::get("https://app.test/application");
        request.set_environment(
            FetchEnvironment::from_url(Url::parse("https://other-shell.test/page").unwrap())
                .unwrap(),
        );

        assert!(matches!(
            store.decision(&request),
            ServiceWorkerDecision::Network
        ));
    }

    #[test]
    fn cache_partitions_follow_the_network_partition_key() {
        let store = NetworkPartitionStore::in_memory();
        let capabilities =
            BrowserFetchCapabilities::new("profile-a").with_network_partition_store(store.clone());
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

        let recreated =
            BrowserFetchCapabilities::new("profile-a").with_network_partition_store(store.clone());
        assert_eq!(
            capabilities.cache_partition(&first).unwrap(),
            recreated.cache_partition(&first).unwrap()
        );
        let other_profile =
            BrowserFetchCapabilities::new("profile-b").with_network_partition_store(store);
        assert_ne!(
            capabilities.cache_partition(&first).unwrap(),
            other_profile.cache_partition(&first).unwrap()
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
    fn unavailable_partition_storage_disables_the_http_cache() {
        let capabilities = BrowserFetchCapabilities::default().without_network_partition_store();
        let mut request = Request::get("https://resource.test/data");
        request.set_environment(
            FetchEnvironment::from_url(Url::parse("https://shell.test/page").unwrap()).unwrap(),
        );

        assert_eq!(capabilities.cache_partition(&request).unwrap(), "");
    }

    #[test]
    fn cross_site_credentials_respect_samesite_top_level_context_and_both_permissions() {
        let policy = Arc::new(RwLock::new(PermissionPolicy::new()));
        let capabilities =
            BrowserFetchCapabilities::new("test").with_permission_policy(policy.clone());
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
        let capabilities = BrowserFetchCapabilities::new("test").with_permission_policy(policy);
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
        let capabilities = BrowserFetchCapabilities::new("test")
            .with_permission_policy(runtime.permission_policy());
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
        // Without a recorded decision, cookies are allowed again.
        runtime.reset_permission(&site, PermissionKind::Cookies);
        assert_eq!(
            capabilities.cookie_header(&request).unwrap().as_deref(),
            Some("sid=original")
        );
    }

    #[test]
    fn first_party_cookies_are_allowed_until_denied() {
        let policy = Arc::new(RwLock::new(PermissionPolicy::new()));
        let capabilities =
            BrowserFetchCapabilities::new("test").with_permission_policy(policy.clone());
        let mut request = Request::get("https://site.test/data");
        request.set_environment(
            FetchEnvironment::from_url(Url::parse("https://site.test/").unwrap()).unwrap(),
        );
        capabilities
            .store_set_cookie(&request, &[net::HeaderValue::from_static("sid=one")])
            .unwrap();
        assert_eq!(
            capabilities.cookie_header(&request).unwrap().as_deref(),
            Some("sid=one")
        );
        policy.write().unwrap().deny(
            security::Origin::new("https", "site.test", None),
            PermissionKind::Cookies,
        );
        assert_eq!(capabilities.cookie_header(&request).unwrap(), None);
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
        policy
            .write()
            .unwrap()
            .deny(site.clone(), PermissionKind::Cookies);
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

    #[test]
    fn request_policy_enforces_connect_src_before_http_work() {
        let policy = Arc::new(RwLock::new(
            ContentSecurityPolicy::with_connect_sources([ConnectSource::Self_]).unwrap(),
        ));
        let capabilities =
            BrowserFetchCapabilities::new("test").with_request_security_policy(policy);
        let mut denied = Request::get("https://api.test/data");
        denied.set_environment(
            FetchEnvironment::from_url(Url::parse("https://app.test/page").unwrap()).unwrap(),
        );
        denied.set_initiator(InitiatorType::Fetch);

        assert!(matches!(
            capabilities.check_request(&denied),
            Err(RequestError::ContentSecurityPolicyDenied)
        ));

        let mut allowed = Request::get("https://app.test/data");
        allowed.set_environment(
            FetchEnvironment::from_url(Url::parse("https://app.test/page").unwrap()).unwrap(),
        );
        assert!(capabilities.check_request(&allowed).is_ok());
    }

    #[test]
    fn connect_src_does_not_block_navigation_or_declarative_subresources() {
        let policy = Arc::new(RwLock::new(
            ContentSecurityPolicy::with_connect_sources([ConnectSource::Self_]).unwrap(),
        ));
        let capabilities =
            BrowserFetchCapabilities::new("test").with_request_security_policy(policy);

        for (destination, initiator) in [
            (RequestDestination::Document, InitiatorType::Document),
            (RequestDestination::Script, InitiatorType::Script),
            (RequestDestination::Style, InitiatorType::Css),
            (RequestDestination::Image, InitiatorType::Image),
        ] {
            let mut request = Request::get("https://cdn.test/resource");
            request.set_environment(
                FetchEnvironment::from_url(Url::parse("https://app.test/page").unwrap()).unwrap(),
            );
            request.set_destination(destination);
            request.set_initiator(initiator);
            assert!(
                capabilities.check_request(&request).is_ok(),
                "{destination:?} must not be governed by connect-src"
            );
        }
    }

    #[test]
    fn request_policy_blocks_active_mixed_content_but_not_images() {
        let capabilities = BrowserFetchCapabilities::new("test");
        let mut request = Request::get("http://cdn.test/app.js");
        request.set_environment(
            FetchEnvironment::from_url(Url::parse("https://app.test/page").unwrap()).unwrap(),
        );
        request.set_destination(RequestDestination::Script);

        assert!(matches!(
            capabilities.check_request(&request),
            Err(RequestError::MixedContentBlocked)
        ));

        request.set_destination(RequestDestination::Image);
        assert!(capabilities.check_request(&request).is_ok());
    }

    #[test]
    fn request_policy_upgrades_insecure_subresources_before_mixed_content_checks() {
        let policy = Arc::new(RwLock::new(
            ContentSecurityPolicy::default().with_upgrade_insecure_requests(),
        ));
        let capabilities =
            BrowserFetchCapabilities::new("test").with_request_security_policy(policy);
        let mut request = Request::get("http://cdn.test/app.js");
        request.set_environment(
            FetchEnvironment::from_url(Url::parse("https://app.test/page").unwrap()).unwrap(),
        );
        request.set_destination(RequestDestination::Script);
        let target = Url::parse(request.url()).unwrap();

        let upgraded = capabilities
            .upgrade_insecure_request(&request, &target)
            .unwrap()
            .unwrap();
        assert_eq!(upgraded.as_str(), "https://cdn.test/app.js");
    }

    fn response_info(url: &str, headers: &[(&str, &str)]) -> ResponseInfo {
        ResponseInfo {
            status: 200,
            status_text: "OK".into(),
            url: url.into(),
            headers: Headers::try_from_strings(headers.iter().copied()).unwrap(),
            response_origin: Some(net::Origin::from_url(&Url::parse(url).unwrap()).unwrap()),
            request_origin: Some(net::Origin::parse("https://app.example.test").unwrap()),
            request_mode: RequestMode::NoCors,
            response_type: ResponseType::Basic,
            redirect_count: 0,
            from_cache: false,
        }
    }

    fn subresource(destination: RequestDestination) -> Request {
        let mut request = Request::get("https://cdn.example.test/resource");
        request.set_environment(
            FetchEnvironment::from_url(Url::parse("https://app.example.test/page").unwrap())
                .unwrap(),
        );
        request.set_destination(destination);
        request
    }

    #[test]
    fn response_policy_enforces_corp_for_cross_origin_resources() {
        let capabilities = BrowserFetchCapabilities::new("test");
        let request = subresource(RequestDestination::Image);

        assert!(
            capabilities
                .check_response(
                    &request,
                    &response_info(
                        "https://cdn.example.test/image.png",
                        &[("cross-origin-resource-policy", "same-site")],
                    ),
                )
                .is_ok()
        );
        assert!(matches!(
            capabilities.check_response(
                &request,
                &response_info(
                    "https://other.test/image.png",
                    &[("cross-origin-resource-policy", "same-site")],
                ),
            ),
            Err(RequestError::CrossOriginResourcePolicyDenied)
        ));
    }

    #[test]
    fn response_policy_applies_nosniff_only_to_executable_destinations() {
        let capabilities = BrowserFetchCapabilities::new("test");
        for (destination, content_type, expected) in [
            (RequestDestination::Script, "text/plain", false),
            (RequestDestination::Style, "text/plain", false),
            (RequestDestination::Worker, "application/javascript", true),
            (RequestDestination::Image, "text/plain", true),
            (RequestDestination::Document, "text/plain", true),
        ] {
            let result = capabilities.check_response(
                &subresource(destination),
                &response_info(
                    "https://cdn.example.test/resource",
                    &[
                        ("x-content-type-options", "nosniff"),
                        ("content-type", content_type),
                    ],
                ),
            );
            assert_eq!(result.is_ok(), expected, "{destination:?}");
        }
    }
}
