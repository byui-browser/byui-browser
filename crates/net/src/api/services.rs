//! Browser-owned capability boundaries for the process-local Fetch engine.

use crate::{
    HeaderName, HeaderValue, Headers, Origin, Request, RequestError, RequestMode, ResponseType,
    SchemeBody, Url,
};

/// Decision made by the service-worker owner before network I/O.
pub enum ServiceWorkerDecision {
    /// No worker intercepts this request, so the network path may continue.
    Network,
    /// A browser-owned worker response that replaces network execution.
    Response(Box<ServiceWorkerResponse>),
    /// A matching worker declined to provide a usable response.
    ///
    /// The engine fails the fetch before HTTP cache, cookie, or transport work.
    Refused(ServiceWorkerRefusal),
}

/// Stable reason a matching service worker cannot handle a request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ServiceWorkerRefusal {
    /// The matching worker was disabled or no longer active.
    Inactive,
    /// The worker rejected this particular request.
    Rejected,
    /// The worker could not produce a response because it failed internally.
    Failed,
}

/// Browser-owned response produced by a service worker.
///
/// This is a transport- and JavaScript-free handoff. The engine validates the
/// metadata, applies normal response policy and filtering, and makes `body`
/// abort-aware before exposing it. Worker responses never enter `net`'s HTTP
/// cache and do not process `Set-Cookie`; a worker's own storage and cookie
/// semantics remain browser-owned.
pub struct ServiceWorkerResponse {
    /// Response URL used for response-origin and filtered-response decisions.
    pub url: Url,
    /// HTTP-like status code assigned by the worker.
    pub status: u16,
    /// Optional printable HTTP reason phrase.
    pub status_text: Option<String>,
    /// Ordered response headers before Fetch filtering.
    pub headers: Vec<(HeaderName, HeaderValue)>,
    /// Optional media type, which must agree with a `Content-Type` header.
    pub media_type: Option<HeaderValue>,
    /// Origin associated with the worker-produced response.
    pub origin: Origin,
    /// Response bytes, stream, or explicit null-body state.
    pub body: SchemeBody,
}

/// Immutable response metadata supplied to browser policy and diagnostics.
///
/// This trusted internal view includes headers such as `Set-Cookie` that are
/// removed before a response reaches ordinary Fetch callers.
#[derive(Clone, Debug)]
pub struct ResponseInfo {
    /// HTTP status code received from the transport.
    pub status: u16,
    /// Canonical HTTP reason phrase; the transport does not retain a custom phrase.
    pub status_text: String,
    /// Final URL for the one supported HTTP exchange.
    pub url: String,
    /// Complete ordered response headers for trusted policy processing.
    pub headers: Headers,
    /// Origin derived from the final response URL.
    pub response_origin: Option<Origin>,
    /// Origin of the client that initiated the request, when supplied.
    pub request_origin: Option<Origin>,
    /// Request mode used to select the exposed response type.
    pub request_mode: RequestMode,
    /// Visibility class selected by the engine before public exposure.
    pub response_type: ResponseType,
    /// Number of redirects followed before this response was approved.
    pub redirect_count: usize,
    /// Whether this response came from the process-local cache.
    pub from_cache: bool,
}

/// Browser-owned authorization and header generation for request phases.
pub trait RequestPolicyService: Send + Sync {
    /// Returns an upgraded target for one request hop when browser policy
    /// requires replacing an insecure URL.
    ///
    /// The controller invokes this before request authorization, cache lookup,
    /// cookies, preflight, or transport for the initial request and each
    /// followed redirect. Returning `Some` replaces only the controller's
    /// active target; [`Request::url`] continues to return the caller's
    /// original input. Implementations must return a fully parsed target and
    /// must not mutate request headers or caller-owned request configuration.
    /// The default keeps the supplied target unchanged.
    fn upgrade_insecure_request(
        &self,
        _request: &Request,
        _target: &Url,
    ) -> Result<Option<Url>, RequestError> {
        Ok(None)
    }

    /// Authorizes a request before cache lookup, cookies, or network I/O.
    ///
    /// The controller invokes this once for the initial request and again for
    /// each followed redirect. Use [`Request::active_url`] when making a
    /// per-hop decision; [`Request::url`] remains the original caller input.
    fn check_request(&self, request: &Request) -> Result<(), RequestError>;

    /// Returns browser-owned request headers for one validated transport hop.
    ///
    /// These values are merged into an internal transport-only channel before
    /// CORS-preflight calculation and after Fetch-owned headers are derived.
    /// The default is empty. Use [`Headers::generated_request_headers`] for
    /// forbidden browser-owned names such as `Sec-Fetch-*`; Fetch-owned
    /// `Origin`, referrer, body, cookie, and preflight fields are rejected.
    fn generated_request_headers(
        &self,
        _request: &Request,
        _target: &Url,
    ) -> Result<Headers, RequestError> {
        Ok(Headers::generated_request_headers())
    }
}

/// Browser-owned authorization and diagnostics for response phases.
pub trait ResponsePolicyService: Send + Sync {
    /// Authorizes complete internal response metadata before public exposure.
    fn check_response(&self, request: &Request, info: &ResponseInfo) -> Result<(), RequestError>;

    /// Observes approved response headers for diagnostics and timing clients.
    ///
    /// Body lifecycle and timing events are outside this first contract slice.
    fn response_headers(&self, _request: &Request, _info: &ResponseInfo) {}

    /// Observes headers from an approved validating `304 Not Modified` response.
    ///
    /// The engine invokes this after the retained representation has passed
    /// normal response authorization and before it is exposed. The supplied
    /// headers are owned by the callback and include internal fields such as
    /// `Set-Cookie`; implementations can apply browser-owned validation
    /// effects without making those fields part of future cache hits.
    fn validation_response_headers(&self, _request: &Request, _headers: Headers) {}
}

/// Browser-owned HTTP cookie selection and storage.
pub trait CookieService: Send + Sync {
    /// Returns the cookie header selected by storage and security policy.
    ///
    /// The engine calls this only when the credentials mode permits credentials.
    fn cookie_header(&self, request: &Request) -> Result<Option<String>, RequestError>;

    /// Processes raw `Set-Cookie` values after response checks have passed.
    fn store_set_cookie(
        &self,
        request: &Request,
        values: &[http::HeaderValue],
    ) -> Result<(), RequestError>;
}

/// Browser-owned service-worker interception decisions.
pub trait ServiceWorkerService: Send + Sync {
    /// Chooses network execution or a worker response for the initial request.
    ///
    /// The controller invokes this once, after initial request authorization
    /// and before HTTP cache, cookies, or transport. Followed network
    /// redirects bypass renewed service-worker selection.
    fn service_worker(&self, request: &Request) -> Result<ServiceWorkerDecision, RequestError>;
}

/// Browser-owned HTTP and CORS-preflight cache isolation.
pub trait CachePartitionService: Send + Sync {
    /// Returns an owned opaque cache partition key for this request.
    ///
    /// The browser/storage owner may restore this identity across controller
    /// recreation, but `net` neither parses nor persists it. Return an empty
    /// key when no HTTP cache partition is available; the engine will use
    /// `no-store` behavior for that request.
    fn cache_partition(&self, request: &Request) -> Result<String, RequestError>;
}
