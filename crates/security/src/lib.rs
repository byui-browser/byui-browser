//! Sandboxing, process isolation helpers, CSP, permissions, and cookie policy.
//!
//! **Owning team**: Security & Storage Team
//!
//! Renderer processes are heavily sandboxed. Any new capability (file access,
//! device APIs, etc.) must be reviewed by this team.

#![forbid(unsafe_code)]

pub mod file_access;
pub mod permissions;

use std::{
    collections::HashMap,
    fmt,
    sync::{Arc, RwLock},
};

use common::ipc::{StorageError as IpcStorageError, StorageRequest};
use url::Url;

use permissions::{PermissionKind, PermissionPolicy, PermissionState};

/// Formats an origin as `scheme://host:port` for log messages.
fn origin_label(origin: &Origin) -> String {
    format!("{}://{}:{}", origin.scheme(), origin.host(), origin.port())
}

/// A web origin: scheme, host, port. Two documents may touch each other's
/// state only when their origins are equal.
// NOT AUTHORITATIVE: placeholder from the Scrum of Scrums team. Reshape the
// types, names, and module layout however your crate's public API needs.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Origin {
    scheme: String,
    host: String,
    port: u16,
}

impl Origin {
    /// Returns the normalized scheme.
    pub fn scheme(&self) -> &str {
        &self.scheme
    }

    /// Returns the normalized host.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// Returns the effective port.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Returns whether this is an opaque origin.
    ///
    /// Opaque origins do not receive origin-scoped web storage, even when a
    /// caller supplies an otherwise allowing permission.
    #[must_use]
    pub fn is_opaque(&self) -> bool {
        self.scheme == "opaque"
    }

    /// Returns the origin serialization exposed to web content.
    ///
    /// Opaque origins serialize as `null`. Tuple origins omit the default port
    /// for HTTP and HTTPS, while non-default ports remain part of the result.
    pub fn ascii_serialization(&self) -> String {
        if self.scheme == "opaque" {
            return "null".to_owned();
        }

        let default_port = match self.scheme.as_str() {
            "http" => 80,
            "https" => 443,
            _ => 0,
        };
        let port = if self.port != 0 && self.port != default_port {
            format!(":{}", self.port)
        } else {
            String::new()
        };
        format!("{}://{}{}", self.scheme, self.host, port)
    }

    /// Creates an origin, using the scheme's default port when omitted.
    pub fn new(scheme: impl Into<String>, host: impl Into<String>, port: Option<u16>) -> Self {
        let scheme = scheme.into().to_ascii_lowercase();
        let host = host.into().to_ascii_lowercase();
        let port = port.unwrap_or(match scheme.as_str() {
            "http" => 80,
            "https" => 443,
            _ => 0,
        });

        Self { scheme, host, port }
    }

    /// Creates an origin with an explicitly specified port.
    pub fn with_port(scheme: impl Into<String>, host: impl Into<String>, port: u16) -> Self {
        Self::new(scheme, host, Some(port))
    }

    /// Creates a clearly identifiable origin for tests and early integration work.
    // TODO(integration): Replace this fixture with the origin supplied by the
    // Networking/HTML URL implementation once those teams expose it.
    pub fn placeholder() -> Self {
        Self::new("https", "placeholder.invalid", None)
    }

    /// Extracts a tuple origin from an absolute HTTP(S) URL.
    ///
    /// URL paths, queries, fragments, and credentials do not participate in
    /// origin identity. Unsupported, malformed, and hostless URLs are
    /// rejected so callers can fail closed; the browser maps those inputs to
    /// an explicit opaque origin when that is the appropriate policy.
    pub fn parse(serialized_url: &str) -> Result<Self, SecurityError> {
        let url = Url::parse(serialized_url).map_err(|_| {
            log::debug!("rejected malformed URL while parsing origin: {serialized_url:?}");
            SecurityError::InvalidOrigin(serialized_url.to_owned())
        })?;

        if !matches!(url.scheme(), "http" | "https") {
            log::debug!("rejected unsupported URL scheme while parsing origin: {serialized_url:?}");
            return Err(SecurityError::InvalidOrigin(serialized_url.to_owned()));
        }

        let host = url.host_str().ok_or_else(|| {
            log::debug!("rejected hostless URL while parsing origin: {serialized_url:?}");
            SecurityError::InvalidOrigin(serialized_url.to_owned())
        })?;
        let port = url.port_or_known_default().ok_or_else(|| {
            log::debug!("rejected URL without an effective port: {serialized_url:?}");
            SecurityError::InvalidOrigin(serialized_url.to_owned())
        })?;

        Ok(Self::with_port(url.scheme(), host, port))
    }
}

/// The key used to associate browser storage with an origin.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StorageKey {
    origin: Origin,
}

impl StorageKey {
    /// Creates a storage key for `origin`.
    pub fn new(origin: Origin) -> Self {
        Self { origin }
    }

    /// Returns the origin associated with this key.
    pub fn get(&self) -> &Origin {
        &self.origin
    }
}

/// A storage key that a renderer context has authorized for use.
///
/// The token borrows the key owned by its [`RendererSecurityContext`]. It can
/// only be created by validating a request or by asking the context for its
/// own key, so storage backends do not have to trust renderer-supplied keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrustedStorageKey<'context> {
    storage_key: &'context StorageKey,
}

impl<'context> TrustedStorageKey<'context> {
    /// Returns the storage key authorized by the renderer context.
    #[must_use]
    pub fn storage_key(self) -> &'context StorageKey {
        self.storage_key
    }
}

/// Why a storage-key authorization request was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageKeyValidationError {
    /// The requested key does not match the context's trusted key.
    Mismatch,
}

impl fmt::Display for StorageKeyValidationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Mismatch => formatter.write_str("storage key does not match renderer context"),
        }
    }
}

impl std::error::Error for StorageKeyValidationError {}

/// The access class requested by a storage IPC message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageOperation {
    /// Read data without changing the storage area.
    Read,
    /// Add, remove, or clear data in the storage area.
    Write,
}

/// Why a storage IPC request was rejected before reaching a backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageAuthorizationError {
    /// The request is not a valid storage operation.
    InvalidRequest,
    /// The renderer does not have permission for the requested operation.
    PermissionDenied,
    /// The requested storage key is not the context's trusted key.
    StorageKeyMismatch,
}

impl fmt::Display for StorageAuthorizationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest => formatter.write_str("invalid storage request"),
            Self::PermissionDenied => formatter.write_str("storage permission denied"),
            Self::StorageKeyMismatch => {
                formatter.write_str("storage key does not match renderer context")
            }
        }
    }
}

impl std::error::Error for StorageAuthorizationError {}

impl From<StorageKeyValidationError> for StorageAuthorizationError {
    fn from(error: StorageKeyValidationError) -> Self {
        match error {
            StorageKeyValidationError::Mismatch => Self::StorageKeyMismatch,
        }
    }
}

impl From<StorageAuthorizationError> for IpcStorageError {
    fn from(error: StorageAuthorizationError) -> Self {
        match error {
            StorageAuthorizationError::InvalidRequest => Self::InvalidRequest,
            StorageAuthorizationError::PermissionDenied
            | StorageAuthorizationError::StorageKeyMismatch => Self::AccessDenied,
        }
    }
}

/// A storage request that passed renderer identity and permission checks.
///
/// The authorized key borrows the renderer context, so it cannot outlive the
/// context that approved the request or be replaced with a renderer-supplied key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuthorizedStorageRequest<'context> {
    operation: StorageOperation,
    storage_key: TrustedStorageKey<'context>,
}

impl<'context> AuthorizedStorageRequest<'context> {
    /// Returns whether the request is a read or write operation.
    #[must_use]
    pub const fn operation(self) -> StorageOperation {
        self.operation
    }

    /// Returns the storage key approved by the renderer context.
    #[must_use]
    pub const fn storage_key(self) -> TrustedStorageKey<'context> {
        self.storage_key
    }
}

/// The renderer's permission to access browser storage.
///
/// This initial policy is all-or-nothing for tuple origins: allowing storage
/// permits both reads and writes. Opaque origins are always denied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoragePermission {
    /// The renderer may read and write storage.
    Allowed,
    /// The renderer may neither read nor write storage.
    Denied,
}

/// Security identity and storage policy for a renderer.
///
/// The origin and associated storage key are fixed when the context is created.
/// Browser-owned contexts may consult a shared policy on each permission check;
/// standalone contexts retain their explicitly supplied decisions.
///
/// Directly changing the origin or permission is not part of the public API:
///
/// ```compile_fail
/// use security::{Origin, RendererSecurityContext, StoragePermission};
///
/// let mut context = RendererSecurityContext::new(
///     Origin::placeholder(),
///     StoragePermission::Denied,
/// );
/// context.origin = Origin::placeholder();
/// context.storage_permission = StoragePermission::Allowed;
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RendererSecurityContext {
    origin: Origin,
    storage_key: StorageKey,
    permissions: HashMap<PermissionKind, PermissionState>,
    live_policy: Option<LivePermissionPolicy>,
}

// Equality describes the policy source, not its changing decisions.
#[derive(Debug, Clone)]
struct LivePermissionPolicy(Arc<RwLock<PermissionPolicy>>);

impl PartialEq for LivePermissionPolicy {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for LivePermissionPolicy {}

impl RendererSecurityContext {
    /// Creates a renderer context for `origin` with the specified storage
    /// permission.
    ///
    /// The storage key is derived from the same origin stored by this context.
    pub fn new(origin: Origin, storage_permission: StoragePermission) -> Self {
        Self::with_permissions(
            origin,
            [
                (
                    PermissionKind::Storage,
                    match storage_permission {
                        StoragePermission::Allowed => PermissionState::Granted,
                        StoragePermission::Denied => PermissionState::Denied,
                    },
                ),
                (PermissionKind::Cookies, PermissionState::Denied),
                (PermissionKind::Geolocation, PermissionState::Denied),
            ],
        )
    }

    /// Creates a renderer context with explicit decisions for browser
    /// capabilities.
    ///
    /// Capabilities omitted from `permissions` are denied. The storage
    /// decision is also exposed through the legacy [`StoragePermission`]
    /// accessors and continues to control trusted storage-key authorization.
    pub fn with_permissions(
        origin: Origin,
        permissions: impl IntoIterator<Item = (PermissionKind, PermissionState)>,
    ) -> Self {
        let permissions: HashMap<PermissionKind, PermissionState> =
            permissions.into_iter().collect();
        let storage_permission = match permissions.get(&PermissionKind::Storage) {
            Some(PermissionState::Granted) => StoragePermission::Allowed,
            Some(PermissionState::Denied) | None => StoragePermission::Denied,
        };
        log::debug!(
            "security context created for {} (storage {:?}, permissions {:?})",
            origin_label(&origin),
            storage_permission,
            permissions
        );
        Self {
            storage_key: StorageKey::new(origin.clone()),
            origin,
            permissions,
            live_policy: None,
        }
    }

    /// Binds permission checks to a browser-owned policy shared across documents.
    ///
    /// Explicit policy decisions override this context's initial decisions;
    /// removing a decision restores those initial defaults. Identity and storage
    /// keys stay fixed. A poisoned policy denies access. Clones share the policy.
    /// Checks authorize new operations; they do not cancel operations already
    /// authorized before a policy change.
    #[must_use]
    pub fn with_permission_policy(mut self, policy: Arc<RwLock<PermissionPolicy>>) -> Self {
        self.live_policy = Some(LivePermissionPolicy(policy));
        self
    }

    /// Returns the renderer's origin.
    pub fn origin(&self) -> &Origin {
        &self.origin
    }

    /// Returns the storage key associated with the renderer's origin.
    pub fn storage_key(&self) -> &StorageKey {
        &self.storage_key
    }

    /// Returns this context's trusted storage key.
    ///
    /// Browser code uses this when it creates a request for the renderer's
    /// own storage area. The returned token borrows the context and cannot be
    /// constructed from an arbitrary [`StorageKey`].
    #[must_use]
    pub fn trusted_storage_key(&self) -> TrustedStorageKey<'_> {
        TrustedStorageKey {
            storage_key: &self.storage_key,
        }
    }

    /// Authorizes a requested storage key against this renderer context.
    ///
    /// Call this at a storage or IPC boundary before using a key supplied by a
    /// renderer. A key for another origin, including a manually constructed
    /// key, is rejected.
    pub fn authorize_storage_key(
        &self,
        requested: &StorageKey,
    ) -> Result<TrustedStorageKey<'_>, StorageKeyValidationError> {
        if requested != &self.storage_key {
            log::warn!(
                "rejected storage key for {}: key does not match renderer context",
                origin_label(&self.origin)
            );
            return Err(StorageKeyValidationError::Mismatch);
        }

        Ok(self.trusted_storage_key())
    }

    /// Authorizes a storage IPC request before a backend is accessed.
    ///
    /// `requested_storage_key` is transport metadata supplied alongside the
    /// request. A successful result contains the only key token accepted by
    /// storage backends.
    pub fn authorize_storage_request(
        &self,
        request: &StorageRequest,
        requested_storage_key: &StorageKey,
    ) -> Result<AuthorizedStorageRequest<'_>, StorageAuthorizationError> {
        let operation = match request {
            StorageRequest::Invalid => {
                log::warn!("rejected invalid storage request");
                return Err(StorageAuthorizationError::InvalidRequest);
            }
            StorageRequest::GetItem { .. } | StorageRequest::Length => StorageOperation::Read,
            StorageRequest::SetItem { .. }
            | StorageRequest::RemoveItem { .. }
            | StorageRequest::Clear => StorageOperation::Write,
        };

        let storage_key = self
            .authorize_storage_key(requested_storage_key)
            .map_err(StorageAuthorizationError::from)?;
        let allowed = match operation {
            StorageOperation::Read => self.can_read_storage(),
            StorageOperation::Write => self.can_write_storage(),
        };

        if !allowed {
            log::warn!(
                "rejected {operation:?} storage request for {}: permission denied",
                origin_label(&self.origin)
            );
            return Err(StorageAuthorizationError::PermissionDenied);
        }

        Ok(AuthorizedStorageRequest {
            operation,
            storage_key,
        })
    }

    /// Whether the renderer is allowed to read storage.
    pub fn can_read_storage(&self) -> bool {
        !self.origin.is_opaque() && self.has_permission(PermissionKind::Storage)
    }

    /// Whether the renderer is allowed to write storage.
    pub fn can_write_storage(&self) -> bool {
        !self.origin.is_opaque() && self.has_permission(PermissionKind::Storage)
    }

    /// Returns the decision for a browser capability in this renderer.
    ///
    /// A bound browser policy is consulted on every call. Missing decisions
    /// fall back to the context's initial decisions; omitted capabilities are
    /// denied. Opaque origins cannot use protected capabilities.
    #[must_use]
    pub fn permission_state(&self, permission: PermissionKind) -> PermissionState {
        if self.origin.is_opaque() {
            return PermissionState::Denied;
        }
        if let Some(policy) = &self.live_policy {
            let Ok(policy) = policy.0.read() else {
                return PermissionState::Denied;
            };
            if let Some(decision) = policy.decision(&self.origin, permission) {
                return decision;
            }
        }
        self.permissions
            .get(&permission)
            .copied()
            .unwrap_or(PermissionState::Denied)
    }

    /// Returns whether this renderer may use `permission`.
    #[must_use]
    pub fn has_permission(&self, permission: PermissionKind) -> bool {
        self.permission_state(permission) == PermissionState::Granted
    }
}

/// Same-origin policy check.
// NOT AUTHORITATIVE: placeholder from the Scrum of Scrums team.
pub fn same_origin(a: &Origin, b: &Origin) -> bool {
    a == b
}

/// A cookie stored in a [`CookieJar`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cookie {
    /// The cookie name.
    pub name: String,
    /// The value sent with the cookie name.
    pub value: String,
    /// The host for which the cookie is visible.
    ///
    /// The current implementation compares this value literally with the
    /// requesting origin's host. It does not yet implement subdomain,
    /// leading-dot, or other full cookie-domain matching rules.
    pub domain: String,
    /// Whether the cookie may be returned only for HTTPS origins.
    pub secure: bool,
}

/// In-memory cookie storage with basic host and secure-transport filtering.
///
/// Cookies are replaced when a new cookie has the same name and domain. The
/// jar does not yet persist cookies or implement expiration, paths, or the
/// complete browser cookie-domain model.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CookieJar {
    cookies: Vec<Cookie>,
}

impl CookieJar {
    /// Creates an empty, in-memory cookie jar.
    pub fn new() -> Self {
        Self::default()
    }

    /// Stores `cookie`, replacing an existing cookie with the same name and domain.
    ///
    /// The `origin` argument is reserved for future validation. It is not
    /// currently used when storing a cookie; callers are responsible for
    /// providing a cookie with the intended domain and secure attributes.
    pub fn store(&mut self, _origin: &Origin, cookie: Cookie) {
        log::debug!(
            "storing cookie {:?} for domain {} (secure: {})",
            cookie.name,
            cookie.domain,
            cookie.secure
        );
        self.cookies
            .retain(|existing| existing.name != cookie.name || existing.domain != cookie.domain);

        self.cookies.push(cookie);
    }

    /// Returns cookies that may be sent to `origin`.
    ///
    /// A cookie is returned when its domain exactly matches the origin host.
    /// Secure cookies are returned only for HTTPS origins. The returned
    /// references point into the jar and are ordered by insertion order.
    pub fn cookies_for(&self, origin: &Origin) -> Vec<&Cookie> {
        let mut matching_cookies = Vec::new();

        for cookie in &self.cookies {
            let domain_matches = cookie.domain == origin.host();
            let secure_connection = origin.scheme() == "https";

            if domain_matches && (!cookie.secure || secure_connection) {
                matching_cookies.push(cookie);
            }
        }

        log::debug!(
            "{} of {} cookies match {}",
            matching_cookies.len(),
            self.cookies.len(),
            origin_label(origin)
        );
        matching_cookies
    }

    /// Formats the cookies visible to `origin` as an HTTP `Cookie` header.
    pub fn header_for(&self, origin: &Origin) -> Option<String> {
        let header = self
            .cookies_for(origin)
            .into_iter()
            .map(|cookie| format!("{}={}", cookie.name, cookie.value))
            .collect::<Vec<_>>()
            .join("; ");
        (!header.is_empty()).then_some(header)
    }
}

/// Security policy failure.
// NOT AUTHORITATIVE: placeholder from the Scrum of Scrums team.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecurityError {
    InvalidOrigin(String),
}

impl fmt::Display for SecurityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidOrigin(u) => write!(f, "invalid origin: {u:?}"),
        }
    }
}

impl std::error::Error for SecurityError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin(scheme: &str, host: &str, port: u16) -> Origin {
        // Once we get a URL parser, we can use it here to test the parse() function. For now, just construct the origin directly.
        Origin::with_port(scheme, host, port)
    }

    #[test]
    fn empty_url_has_no_origin() {
        assert_eq!(
            Origin::parse(""),
            Err(SecurityError::InvalidOrigin(String::new()))
        );
    }

    #[test]
    fn identical_origins_are_same_origin() {
        let a = origin("https", "byui.edu", 443);
        assert!(same_origin(&a, &a.clone()));
    }

    #[test]
    fn differing_port_or_scheme_is_cross_origin() {
        let a = origin("https", "byui.edu", 443);
        assert!(!same_origin(&a, &origin("https", "byui.edu", 8443)));
        assert!(!same_origin(&a, &origin("http", "byui.edu", 443)));
    }

    #[test]
    fn differing_hosts_are_cross_origin() {
        assert_ne!(
            origin("https", "byui.edu", 443),
            origin("https", "example.com", 443)
        );
    }

    #[test]
    fn renderer_context_defaults_omitted_permissions_to_denied() {
        let context = RendererSecurityContext::with_permissions(
            origin("https", "byui.edu", 443),
            [(PermissionKind::Cookies, PermissionState::Granted)],
        );

        assert!(context.has_permission(PermissionKind::Cookies));
        assert_eq!(
            context.permission_state(PermissionKind::Geolocation),
            PermissionState::Denied
        );
        assert!(!context.can_read_storage());
    }

    #[test]
    fn default_ports_are_scheme_specific() {
        assert_eq!(Origin::new("http", "example.com", None).port(), 80);
        assert_eq!(Origin::new("https", "example.com", None).port(), 443);
        assert_ne!(
            Origin::new("http", "example.com", None),
            Origin::new("https", "example.com", None)
        );
    }

    #[test]
    fn scheme_and_host_are_normalized() {
        assert_eq!(
            Origin::new("HTTPS", "EXAMPLE.COM", None),
            Origin::new("https", "example.com", Some(443))
        );
    }

    #[test]
    fn opaque_origins_are_identifiable() {
        assert!(Origin::new("opaque", "", None).is_opaque());
        assert!(!Origin::new("https", "example.com", None).is_opaque());
    }

    #[test]
    fn placeholder_origin_can_create_storage_key() {
        let origin = Origin::placeholder();
        let key = StorageKey::new(origin.clone());

        assert_eq!(key.get(), &origin);
    }

    #[test]
    fn storage_key_identifies_its_origin() {
        let origin = Origin::new("https", "byui.edu", None);
        let key = StorageKey::new(origin.clone());

        assert_eq!(key.get(), &origin);
        assert_eq!(key, StorageKey::new(origin));
    }

    #[test]
    fn renderer_context_stores_origin_and_matching_storage_key() {
        let origin = origin("https", "byui.edu", 443);
        let context = RendererSecurityContext::new(origin.clone(), StoragePermission::Allowed);

        assert_eq!(context.origin(), &origin);
        assert_eq!(context.storage_key().get(), &origin);
    }

    #[test]
    fn different_origins_have_different_storage_keys() {
        let first = RendererSecurityContext::new(
            origin("https", "byui.edu", 443),
            StoragePermission::Allowed,
        );
        let second = RendererSecurityContext::new(
            origin("https", "example.com", 443),
            StoragePermission::Allowed,
        );

        assert_ne!(first.storage_key(), second.storage_key());
    }

    #[test]
    fn allowed_renderer_can_read_and_write_storage() {
        let context = RendererSecurityContext::new(
            origin("https", "byui.edu", 443),
            StoragePermission::Allowed,
        );

        assert!(context.can_read_storage());
        assert!(context.can_write_storage());
    }

    #[test]
    fn denied_renderer_cannot_read_or_write_storage() {
        let context = RendererSecurityContext::new(
            origin("https", "byui.edu", 443),
            StoragePermission::Denied,
        );

        assert!(!context.can_read_storage());
        assert!(!context.can_write_storage());
    }

    #[test]
    fn opaque_renderer_cannot_read_or_write_storage_even_when_allowed() {
        let context = RendererSecurityContext::new(
            Origin::new("opaque", "", None),
            StoragePermission::Allowed,
        );

        assert!(!context.can_read_storage());
        assert!(!context.can_write_storage());
    }

    #[test]
    fn renderer_context_exposes_only_immutable_identity_and_policy() {
        let origin = origin("https", "byui.edu", 443);
        let context = RendererSecurityContext::new(origin.clone(), StoragePermission::Denied);

        assert_eq!(context.origin(), &origin);
        assert_eq!(context.storage_key().get(), &origin);
        assert!(!context.can_read_storage());
        assert!(!context.can_write_storage());
    }

    #[test]
    fn renderer_context_authorizes_its_own_storage_key() {
        let context = RendererSecurityContext::new(
            origin("https", "byui.edu", 443),
            StoragePermission::Allowed,
        );

        let authorized = context
            .authorize_storage_key(context.storage_key())
            .expect("context key should be authorized");

        assert_eq!(authorized.storage_key(), context.storage_key());
    }

    #[test]
    fn renderer_context_rejects_another_origins_storage_key() {
        let context = RendererSecurityContext::new(
            origin("https", "byui.edu", 443),
            StoragePermission::Allowed,
        );
        let forged = StorageKey::new(origin("https", "example.com", 443));

        assert_eq!(
            context.authorize_storage_key(&forged),
            Err(StorageKeyValidationError::Mismatch)
        );
    }

    #[test]
    fn trusted_storage_key_comes_from_context() {
        let context = RendererSecurityContext::new(
            origin("https", "byui.edu", 443),
            StoragePermission::Allowed,
        );

        assert_eq!(
            context.trusted_storage_key().storage_key(),
            context.storage_key()
        );
    }

    #[test]
    fn allowed_reads_and_writes_are_authorized() {
        let context = RendererSecurityContext::new(
            origin("https", "byui.edu", 443),
            StoragePermission::Allowed,
        );

        let read = context
            .authorize_storage_request(
                &StorageRequest::GetItem { key: "name".into() },
                context.storage_key(),
            )
            .expect("allowed read should be authorized");
        let write = context
            .authorize_storage_request(
                &StorageRequest::SetItem {
                    key: "name".into(),
                    value: "Nestor".into(),
                },
                context.storage_key(),
            )
            .expect("allowed write should be authorized");

        assert_eq!(read.operation(), StorageOperation::Read);
        assert_eq!(write.operation(), StorageOperation::Write);
        assert_eq!(read.storage_key().storage_key(), context.storage_key());
    }

    #[test]
    fn denied_reads_and_writes_are_rejected() {
        let context = RendererSecurityContext::new(
            origin("https", "byui.edu", 443),
            StoragePermission::Denied,
        );

        for request in [
            StorageRequest::GetItem { key: "name".into() },
            StorageRequest::SetItem {
                key: "name".into(),
                value: "Nestor".into(),
            },
        ] {
            assert_eq!(
                context.authorize_storage_request(&request, context.storage_key()),
                Err(StorageAuthorizationError::PermissionDenied)
            );
        }
    }

    #[test]
    fn mismatched_keys_are_rejected_before_permission_is_checked() {
        let context = RendererSecurityContext::new(
            origin("https", "byui.edu", 443),
            StoragePermission::Allowed,
        );
        let forged = StorageKey::new(origin("https", "example.com", 443));

        assert_eq!(
            context.authorize_storage_request(
                &StorageRequest::SetItem {
                    key: "name".into(),
                    value: "Nestor".into(),
                },
                &forged,
            ),
            Err(StorageAuthorizationError::StorageKeyMismatch)
        );
    }

    #[test]
    fn invalid_requests_are_rejected_without_panicking() {
        let context = RendererSecurityContext::new(
            origin("https", "byui.edu", 443),
            StoragePermission::Allowed,
        );

        assert_eq!(
            context.authorize_storage_request(&StorageRequest::Invalid, context.storage_key()),
            Err(StorageAuthorizationError::InvalidRequest)
        );
    }

    #[test]
    fn authorization_errors_map_to_consistent_ipc_errors() {
        assert_eq!(
            IpcStorageError::from(StorageAuthorizationError::PermissionDenied),
            IpcStorageError::AccessDenied
        );
        assert_eq!(
            IpcStorageError::from(StorageAuthorizationError::StorageKeyMismatch),
            IpcStorageError::AccessDenied
        );
        assert_eq!(
            IpcStorageError::from(StorageAuthorizationError::InvalidRequest),
            IpcStorageError::InvalidRequest
        );
    }

    #[test]
    fn empty_jar_sends_nothing() {
        let jar = CookieJar::new();
        assert!(
            jar.cookies_for(&origin("https", "byui.edu", 443))
                .is_empty()
        );
    }

    #[test]
    fn stores_and_returns_cookie_for_matching_origin() {
        let site = origin("https", "byui.edu", 443);
        let mut jar = CookieJar::new();

        jar.store(
            &site,
            Cookie {
                name: "session".into(),
                value: "abc123".into(),
                domain: "byui.edu".into(),
                secure: false,
            },
        );

        let cookies = jar.cookies_for(&site);

        assert_eq!(cookies.len(), 1);
        assert_eq!(cookies[0].name, "session");
        assert_eq!(cookies[0].value, "abc123");
    }

    #[test]
    fn does_not_return_cookie_for_different_origin() {
        let site = origin("https", "byui.edu", 443);
        let other_site = origin("https", "example.com", 443);
        let mut jar = CookieJar::new();

        jar.store(
            &site,
            Cookie {
                name: "session".into(),
                value: "abc123".into(),
                domain: "byui.edu".into(),
                secure: false,
            },
        );

        let cookies = jar.cookies_for(&other_site);

        assert!(cookies.is_empty());
    }

    #[test]
    fn secure_cookie_is_only_returned_for_https() {
        let https_site = origin("https", "byui.edu", 443);
        let http_site = origin("http", "byui.edu", 80);
        let mut jar = CookieJar::new();

        jar.store(
            &https_site,
            Cookie {
                name: "session".into(),
                value: "abc123".into(),
                domain: "byui.edu".into(),
                secure: true,
            },
        );

        assert_eq!(jar.cookies_for(&https_site).len(), 1);
        assert!(jar.cookies_for(&http_site).is_empty());
    }

    #[test]
    fn newer_cookie_replaces_old_cookie() {
        let site = origin("https", "byui.edu", 443);
        let mut jar = CookieJar::new();

        jar.store(
            &site,
            Cookie {
                name: "session".into(),
                value: "old-value".into(),
                domain: "byui.edu".into(),
                secure: false,
            },
        );

        jar.store(
            &site,
            Cookie {
                name: "session".into(),
                value: "new-value".into(),
                domain: "byui.edu".into(),
                secure: false,
            },
        );

        let cookies = jar.cookies_for(&site);

        assert_eq!(cookies.len(), 1);
        assert_eq!(cookies[0].value, "new-value");
    }
}

#[cfg(test)]
mod live_permission_tests {
    use super::*;

    #[test]
    fn shared_policy_changes_permissions_without_changing_identity() {
        let site = Origin::new("https", "example.test", None);
        let policy = Arc::new(RwLock::new(PermissionPolicy::new()));
        let context = RendererSecurityContext::new(site.clone(), StoragePermission::Allowed)
            .with_permission_policy(Arc::clone(&policy));
        let clone = context.clone();
        let other = RendererSecurityContext::new(
            Origin::new("https", "other.test", None),
            StoragePermission::Allowed,
        )
        .with_permission_policy(Arc::clone(&policy));
        policy
            .write()
            .unwrap()
            .deny(site.clone(), PermissionKind::Storage);
        assert!(!context.can_read_storage());
        assert!(!clone.can_write_storage());
        assert!(other.can_write_storage());
        assert_eq!(context.origin(), &site);
        assert_eq!(context.storage_key().get(), &site);
        assert_eq!(
            context.authorize_storage_request(&StorageRequest::Length, context.storage_key()),
            Err(StorageAuthorizationError::PermissionDenied)
        );
        policy
            .write()
            .unwrap()
            .grant(site.clone(), PermissionKind::Storage);
        assert!(clone.can_write_storage());
        policy
            .write()
            .unwrap()
            .revoke(&site, PermissionKind::Storage);
        assert!(clone.can_read_storage());
    }

    #[test]
    fn opaque_context_cannot_gain_permissions_from_shared_policy() {
        let origin = Origin::new("opaque", "", None);
        let policy = Arc::new(RwLock::new(PermissionPolicy::new()));
        policy
            .write()
            .unwrap()
            .grant(origin.clone(), PermissionKind::Storage);
        policy
            .write()
            .unwrap()
            .grant(origin.clone(), PermissionKind::Cookies);
        let context = RendererSecurityContext::new(origin, StoragePermission::Allowed)
            .with_permission_policy(policy);
        assert!(!context.can_read_storage());
        assert!(!context.has_permission(PermissionKind::Cookies));
    }

    #[test]
    fn poisoned_policy_denies_previously_allowed_storage() {
        let policy = Arc::new(RwLock::new(PermissionPolicy::new()));
        let context =
            RendererSecurityContext::new(Origin::placeholder(), StoragePermission::Allowed)
                .with_permission_policy(Arc::clone(&policy));
        let _ = std::thread::spawn(move || {
            let _guard = policy.write().unwrap();
            panic!("poison policy for test");
        })
        .join();
        assert!(!context.can_read_storage());
        assert!(!context.can_write_storage());
    }
}
