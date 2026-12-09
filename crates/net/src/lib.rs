//! Rust Fetch engine boundary for browser and other Rust consumers.
//!
//! **Owning team**: Networking Team
//!
//! [`RequestController::fetch`] returns a filtered [`Response`] as soon as its
//! response headers pass Fetch filtering. [`Body`] is the sole body channel;
//! it is abort-aware and network errors can arrive while it is consumed.
//! The transport and its Reqwest header/status/stream types stay behind this
//! response boundary. The `webapis` crate adapts these Rust values to
//! JavaScript objects, promises, and streams; this crate owns no JS identity.
//! Optional [`NetworkObserver`] implementations receive best-effort,
//! non-blocking lifecycle diagnostics without affecting Fetch results. The
//! Observer events cover request preparation, cache and preflight decisions,
//! scheduler admission, transport, redirects, response finalization, and
//! completion or failure; it does not expose bodies, credentials, or error
//! strings.
//!
//! The engine coordinates process-local scheduling and a small in-memory cache.
//! Durable storage, security policy, service workers, client context, and
//! diagnostics may be collected through [`NetworkObserver`], while browser
//! policy and durable state enter through focused request, response, cookie,
//! service-worker, and cache-partition capabilities. Renderer
//! processes do not open sockets directly.
//!
//! The current transport executes HTTP(S) requests. Relative URLs require a
//! [`FetchEnvironment`] with a base URL. Engine-owned `data:` and the exact
//! `about:blank` URL are resolved locally; `blob:`, `file:`, and `byui:` require
//! matching providers installed with [`RequestController::builder`]. Unsupported schemes
//! return [`RequestError::UnsupportedScheme`]. Local schemes bypass HTTP
//! transport, cookies, and the HTTP cache. Provider resolution and streams
//! observe request cancellation, and provider metadata is validated before
//! public response exposure. Provider-backed local resources accept only `GET`
//! and `HEAD`; other methods fail before provider lookup.
//! This engine slice supports basic same-origin responses, simple and
//! preflighted CORS checks with a process-local permission cache, opaque
//! no-CORS views, and forbidden response-header filtering.
//! Requests requiring absent providers or algorithms fail with a typed
//! [`RequestError::UnsupportedFeature`] before transport. HTTP redirects are
//! handled by the controller according to [`RedirectMode`]. See the
//! [engine contract](../docs/fetch-engine-contract.md) for the supported subset.

// Flag to forbid unsafe code. This is security-critical and permanant.
#![forbid(unsafe_code)]

// TODO(net): Add persistent cookie storage, browser security integrations, and HTTP/3 transport.

mod api;
mod cache;
mod engine;
mod log_url;
mod policy;
mod scheduling;
mod transport;

#[cfg(test)]
mod tests;

pub use api::{
    body::{Blob, Body, BodyStatus, FormData, FormDataEntry},
    cancellation::{AbortController, AbortSignal},
    client_hints::ClientHints,
    config::Config,
    diagnostics::{NetworkEvent, NetworkObserver, NetworkPhase},
    error::{ProviderErrorKind, RequestError},
    headers::{HeaderGuard, Headers},
    providers::{
        BlobProvider, FileProvider, PageProvider, ProviderBodyStream, ProviderFuture, SchemeBody,
        SchemeProviders, SchemeResource,
    },
    request::{
        CacheMode, CredentialsMode, DocumentPolicy, FetchContext, FetchEnvironment, InitiatorType,
        NetworkPartitionKey, Origin, RedirectMode, Referrer, ReferrerPolicy, Request,
        RequestDestination, RequestDuplex, RequestMode, RequestPriority, ServiceWorkersMode,
    },
    response::{Response, ResponseType},
    services::{
        CachePartitionService, CookieService, RequestPolicyService, ResponseInfo,
        ResponsePolicyService, ServiceWorkerDecision, ServiceWorkerRefusal, ServiceWorkerResponse,
        ServiceWorkerService,
    },
};
pub use api::{fetch_metadata, html_encoding};
pub use engine::{RequestController, RequestControllerBuilder};
pub use http::{HeaderName, HeaderValue, Method};
pub use url::Url;
