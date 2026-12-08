use http::Method;
use url::Url;

use crate::api::{Headers, body::Body, cancellation::AbortSignal};

use super::{
    CacheMode, CredentialsMode, FetchContext, FetchEnvironment, InitiatorType, RedirectMode,
    Request, RequestDestination, RequestMode, RequestPriority, ServiceWorkersMode,
};

impl Request {
    /// Returns the original URL string supplied for this request.
    pub fn url(&self) -> &str {
        &self.url
    }
    /// Returns the URL currently being processed by the controller.
    ///
    /// Before preparation this is the original URL supplied by the caller.
    /// During a redirect chain it is the URL of the current hop. Browser
    /// services that make per-hop decisions should use this rather than
    /// [`Request::url`], which intentionally preserves the original input.
    pub fn active_url(&self) -> &str {
        self.execution
            .current_url
            .as_ref()
            .map(Url::as_str)
            .unwrap_or(&self.url)
    }
    /// Returns this request's process-local identity.
    ///
    /// The identifier is stable across clones and is intended for
    /// browser-owned request bookkeeping. It does not itself authorize any
    /// operation.
    pub fn id(&self) -> u64 {
        self.id
    }
    /// Returns the normalized HTTP method.
    pub fn method(&self) -> &Method {
        &self.method
    }
    /// Returns the guarded request header list.
    pub fn headers(&self) -> &Headers {
        &self.headers
    }
    /// Returns this request's optional body.
    pub fn body(&self) -> Option<&Body> {
        self.body.as_ref()
    }

    /// Returns an independently consumable copy of this request's buffered
    /// body, or `None` when the request has no body.
    pub fn clone_body(&self) -> Result<Option<Body>, crate::RequestError> {
        self.body
            .as_ref()
            .map(Body::try_duplicate_buffered)
            .transpose()
    }

    /// Returns the configured cache mode exposed by the Fetch `Request` API.
    pub fn cache(&self) -> CacheMode {
        self.cache_mode
    }

    /// Returns the configured redirect mode exposed by the Fetch `Request` API.
    pub fn redirect(&self) -> RedirectMode {
        self.redirect_mode
    }
    /// Returns the cache mode after applying Fetch's caller-validator rule.
    ///
    /// A default-mode request that already carries a conditional validator must
    /// bypass cache lookup and storage. This preserves the caller's conditional
    /// request semantics instead of combining them with a cached validator.
    pub(crate) fn cache_mode(&self) -> CacheMode {
        if self.cache_mode == CacheMode::Default && self.has_caller_validator() {
            CacheMode::NoStore
        } else {
            self.cache_mode
        }
    }
    /// Returns the configured redirect mode.
    pub(crate) fn redirect_mode(&self) -> RedirectMode {
        self.redirect_mode
    }
    /// Returns the resource destination used by browser security policy and generated headers.
    pub fn destination(&self) -> RequestDestination {
        self.destination
    }
    /// Returns whether a user activation initiated this request.
    ///
    /// Browser policy uses this signal when deciding whether a navigation may
    /// carry user-activation metadata. It is request-scoped and remains true
    /// across redirects belonging to the same fetch.
    pub fn has_user_activation(&self) -> bool {
        self.user_activation
    }
    /// Returns whether the user started this request from browser UI (such
    /// as an address typed in the toolbar) rather than a page.
    ///
    /// Fetch Metadata reports such navigations as `Sec-Fetch-Site: none`.
    pub fn is_browser_initiated(&self) -> bool {
        self.browser_initiated
    }
    /// Returns whether service-worker interception remains enabled.
    pub(crate) fn service_workers_mode(&self) -> ServiceWorkersMode {
        self.service_workers
    }
    /// Returns the request initiator category.
    pub fn initiator(&self) -> InitiatorType {
        self.initiator
    }
    /// Returns optional subresource-integrity metadata.
    pub(crate) fn integrity(&self) -> Option<&str> {
        self.integrity.as_deref()
    }
    /// Returns the request's cryptographic nonce metadata: the `nonce` of the
    /// element that started it, such as a `<script nonce>`, or `None`.
    ///
    /// Content Security Policy checks compare it with the policy's
    /// `'nonce-…'` sources.
    pub fn cryptographic_nonce(&self) -> Option<&str> {
        self.cryptographic_nonce.as_deref()
    }
    /// Returns whether Fetch keepalive lifetime was requested.
    pub(crate) fn keepalive(&self) -> bool {
        self.keepalive
    }
    /// Returns the configured scheduling priority.
    pub(crate) fn priority(&self) -> RequestPriority {
        self.priority
    }
    /// Returns the complete client and policy context.
    pub(crate) fn context(&self) -> &FetchContext {
        &self.context
    }
    /// Removes and returns the body for a single ownership transfer.
    pub(crate) fn take_body(&mut self) -> Option<Body> {
        self.body.take()
    }
    /// Returns the resolved current URL once request preparation has run.
    pub fn current_url(&self) -> Option<&Url> {
        self.execution.current_url.as_ref()
    }
    /// Returns the configured request mode.
    pub fn mode(&self) -> RequestMode {
        self.context.mode
    }
    /// Returns whether trusted loader metadata identifies a GET navigation.
    ///
    /// Requires Navigate mode, Document destination and initiator, GET, and a
    /// nonopaque client origin. JavaScript Fetch bindings must never populate
    /// these document fields from page input. This is in-process bookkeeping,
    /// not an authorization token for future untrusted renderer IPC. POST/frame
    /// navigations and document lifecycle handling remain unsupported here.
    pub fn is_document_navigation(&self) -> bool {
        self.mode() == RequestMode::Navigate
            && self.method == Method::GET
            && self.destination == RequestDestination::Document
            && self.initiator == InitiatorType::Document
            && self
                .environment()
                .origin
                .as_ref()
                .is_some_and(|origin| !origin.is_opaque())
    }
    /// Returns the configured credentials mode.
    pub fn credentials_mode(&self) -> CredentialsMode {
        self.context.credentials
    }
    /// Returns the client environment used to derive URL and origin state.
    pub fn environment(&self) -> &FetchEnvironment {
        &self.context.environment
    }
    /// Returns all URLs visited by this request, in order.
    pub fn url_list(&self) -> &[Url] {
        &self.execution.url_list
    }
    /// Returns the number of redirects followed so far.
    pub fn redirect_count(&self) -> usize {
        self.execution.redirect_count
    }
    /// Returns the browser-selected cache partition for this execution.
    pub(crate) fn cache_partition(&self) -> Option<&str> {
        self.execution.cache_partition.as_deref()
    }
    /// Returns the cancellation signal associated with this request.
    ///
    /// Scheme providers may clone the signal when provider-owned work must
    /// outlive the initial resolution future.
    pub fn signal(&self) -> &AbortSignal {
        &self.signal
    }

    /// Reports whether the caller supplied a conditional request validator.
    fn has_caller_validator(&self) -> bool {
        [
            "if-modified-since",
            "if-none-match",
            "if-unmodified-since",
            "if-match",
            "if-range",
        ]
        .into_iter()
        .any(|name| self.headers.has(name))
    }
}
