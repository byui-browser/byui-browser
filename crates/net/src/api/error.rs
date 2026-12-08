//! Errors exposed by the networking client.

use crate::{HeaderGuard, ServiceWorkerRefusal};

/// Stable categories returned by browser-owned Fetch scheme providers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderErrorKind {
    /// The requested resource does not exist.
    ResourceMissing,
    /// The requested resource exists but is not a type the provider can serve.
    UnsupportedResource,
    /// A previously valid resource is no longer available.
    Revoked,
    /// Browser authorization or sandbox policy denied access.
    AccessDenied,
    /// The provider rejected work because its bounded resource budget is full.
    ResourceExhausted,
    /// The provider failed after beginning its operation.
    Io,
    /// The provider returned metadata that violates its contract.
    MalformedMetadata,
    /// The provider returned an invalid or unavailable origin.
    InvalidOrigin,
}

/// Errors that can occur while preparing, executing, or consuming a fetch.
///
/// URL, method, header, capability, keepalive, and scheduler errors occur
/// before public response headers and do not consume a response body. Correct
/// the request before retrying; a one-shot request body can still be unusable
/// if an earlier attempt consumed it. `Transport` and `Aborted` can also occur
/// while a response body is being streamed. In that case the stream is spent.
/// `CorsDenied`, `SameOriginViolation`, `CrossOriginResourcePolicyDenied`,
/// `MimeTypeBlocked`, and `RedirectFailure` occur after
/// internal headers but before public exposure; the internal body is dropped.
/// A retry always requires a new request and a replayable request body.
///
/// | Variants | Recovery and body effect |
/// | --- | --- |
/// | `Initialization` | Fix client configuration; no request or response body exists. |
/// | `InvalidUrl`, `InvalidOrigin`, `InvalidMethod`, `ForbiddenMethod`, `NoCorsMethod`, `ForbiddenHeader`, `InvalidHeaderName`, `InvalidHeaderValue`, `ImmutableHeaders`, `InvalidHeaderGuardTransition`, `BodyNotAllowed`, `StreamingBodyRequiresDuplex`, `KeepaliveBodyTooLarge`, `ContentSecurityPolicyDenied`, `MixedContentBlocked`, `UnsupportedScheme`, `UnsupportedFeature`, `MissingProvider`, `Provider`, `InvalidResponse` | Correct the request, provider, or response metadata; no body is exposed by this failed attempt. |
/// | `SchedulerClosed` | Use a live controller; the request body was not sent. |
/// | `NetworkError` | A cache-only miss; retry after cache state changes or choose another cache mode. No body was consumed. |
/// | `BodyAlreadyConsumed` | The request body was spent by a prior attempt; create a fresh body. |
/// | `BodyNotCloneable` | Clone before disturbing the body, or use a replayable source. The original body remains authoritative. |
/// | `BodyDecode`, `BodyJson`, `BodyFormData` | The body was read but could not be decoded or parsed; retry with a fresh response body. |
/// | `CorsDenied`, `SameOriginViolation`, `CrossOriginResourcePolicyDenied`, `MimeTypeBlocked`, `RedirectFailure` | Internal headers arrived; the internal response body is discarded. The request body may have been sent. |
/// | `Transport`, `Aborted` | May occur before public headers or during streaming. The request body may have been sent; a delivered response stream is spent. |
#[derive(Clone, Debug)]
pub enum RequestError {
    /// A network failure before headers; retrying requires a new request.
    NetworkError,
    /// The request URL could not be parsed.
    InvalidUrl(String),
    /// The HTTP transport failed. Its message is diagnostic, not a stable API.
    Transport(String),
    /// HTTP client construction failed before any request or body was used.
    Initialization(String),
    /// CORS checks denied access before any response was exposed.
    CorsDenied,
    /// Same-origin mode rejected a cross-origin result before exposure.
    SameOriginViolation,
    /// Browser-owned Content Security Policy denied the request before side effects.
    ContentSecurityPolicyDenied,
    /// An HTTPS client requested active HTTP content before side effects.
    MixedContentBlocked,
    /// `Cross-Origin-Resource-Policy` denied the response before exposure.
    CrossOriginResourcePolicyDenied,
    /// `X-Content-Type-Options: nosniff` rejected the response MIME type.
    MimeTypeBlocked,
    /// Subresource Integrity metadata is malformed or uses no supported digest.
    IntegrityMetadata,
    /// No supported Subresource Integrity digest matched the complete response body.
    IntegrityMismatch,
    /// The response body exceeded the configured Subresource Integrity buffer limit.
    IntegrityBodyTooLarge {
        /// Maximum verified body size, in bytes.
        limit: usize,
    },
    /// A redirect could not be processed under the selected redirect mode.
    RedirectFailure,
    /// A request selected a capability without an installed provider.
    UnsupportedFeature(&'static str),
    /// A scheme requires a browser-owned provider that was not installed.
    MissingProvider(&'static str),
    /// A browser-owned provider failed with a stable capability outcome.
    Provider {
        /// Stable provider name used for diagnostics and routing assertions.
        provider: &'static str,
        /// Stable failure category that callers may match.
        kind: ProviderErrorKind,
    },
    /// A matching service worker refused the request before network work.
    ServiceWorkerRefused(ServiceWorkerRefusal),
    /// The URL uses a scheme unsupported by the HTTP transport.
    UnsupportedScheme(String),
    /// A provider or transport adapter returned invalid response metadata.
    InvalidResponse(String),
    /// The serialized origin is malformed or is not an HTTP(S) origin.
    InvalidOrigin(String),
    /// The request method is not a valid HTTP token.
    InvalidMethod(String),
    /// Fetch forbids this request method.
    ForbiddenMethod(String),
    /// The method is outside the GET/HEAD/POST set allowed by no-CORS mode.
    NoCorsMethod(String),
    /// Fetch forbids this request header under the active header guard.
    ForbiddenHeader(String),
    /// A header name failed HTTP token validation.
    InvalidHeaderName(String),
    /// A header value failed HTTP field-value validation.
    InvalidHeaderValue(String),
    /// A caller attempted to mutate an immutable response header collection.
    ImmutableHeaders,
    /// A header collection cannot move from a stricter guard to a looser one.
    InvalidHeaderGuardTransition {
        /// Guard active before the rejected transition.
        from: HeaderGuard,
        /// Requested guard that would loosen or cross header channels.
        to: HeaderGuard,
    },
    /// A request body cannot be sent with this method.
    BodyNotAllowed(String),
    /// A streaming request body requires `duplex: half` semantics.
    StreamingBodyRequiresDuplex,
    /// A one-shot request body was consumed by an earlier send attempt.
    /// This failure occurs before headers; the original body cannot be retried.
    BodyAlreadyConsumed,
    /// A body consumption helper was called after another reader started.
    BodyAlreadyUsed,
    /// A body cannot be cloned in its current state or without stream teeing.
    BodyNotCloneable,
    /// Body bytes could not be decoded using the selected character encoding.
    BodyDecode(String),
    /// Body bytes are not valid JSON for the requested Rust type.
    BodyJson(String),
    /// Body bytes are not valid supported form data.
    BodyFormData(String),
    /// The keepalive body exceeds the configured byte quota.
    KeepaliveBodyTooLarge {
        /// Maximum body size, in bytes, accepted by the controller.
        limit: u64,
    },
    /// The scheduler was shut down before the request could run.
    SchedulerClosed,
    /// The request was aborted before completion.
    Aborted,
}

impl std::fmt::Display for RequestError {
    /// Formats the error for logs and user-facing diagnostics.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NetworkError => f.write_str("Fetch network error"),
            Self::InvalidUrl(url) => write!(f, "Invalid request URL: {url}"),
            Self::Transport(error) => write!(f, "Request failed: {error}"),
            Self::Initialization(error) => write!(f, "HTTP client initialization failed: {error}"),
            Self::CorsDenied => f.write_str("CORS check denied the response"),
            Self::SameOriginViolation => f.write_str("Same-origin request crossed origins"),
            Self::ContentSecurityPolicyDenied => {
                f.write_str("Content Security Policy denied the request")
            }
            Self::MixedContentBlocked => f.write_str("Active mixed content was blocked"),
            Self::CrossOriginResourcePolicyDenied => {
                f.write_str("Cross-Origin-Resource-Policy denied the response")
            }
            Self::MimeTypeBlocked => {
                f.write_str("X-Content-Type-Options blocked the response MIME type")
            }
            Self::IntegrityMetadata => f.write_str("Subresource Integrity metadata is invalid"),
            Self::IntegrityMismatch => f.write_str("Subresource Integrity digest did not match"),
            Self::IntegrityBodyTooLarge { limit } => {
                write!(
                    f,
                    "Response body exceeds Subresource Integrity limit of {limit} bytes"
                )
            }
            Self::RedirectFailure => f.write_str("Redirect could not be processed"),
            Self::UnsupportedFeature(feature) => write!(f, "Unsupported Fetch feature: {feature}"),
            Self::MissingProvider(provider) => write!(f, "Missing Fetch provider: {provider}"),
            Self::Provider { provider, kind } => {
                write!(f, "Fetch provider {provider} failed: {kind:?}")
            }
            Self::ServiceWorkerRefused(refusal) => {
                write!(f, "Service worker refused the request: {refusal:?}")
            }
            Self::UnsupportedScheme(scheme) => write!(f, "Unsupported URL scheme: {scheme}"),
            Self::InvalidResponse(response) => write!(f, "Invalid response: {response}"),
            Self::InvalidOrigin(origin) => write!(f, "Invalid request origin: {origin}"),
            Self::InvalidMethod(method) => write!(f, "Invalid request method: {method}"),
            Self::ForbiddenMethod(method) => write!(f, "Forbidden request method: {method}"),
            Self::NoCorsMethod(method) => {
                write!(f, "Method is not allowed in no-CORS mode: {method}")
            }
            Self::ForbiddenHeader(name) => write!(f, "Forbidden request header: {name}"),
            Self::InvalidHeaderName(name) => write!(f, "Invalid header name: {name}"),
            Self::InvalidHeaderValue(name) => write!(f, "Invalid header value for: {name}"),
            Self::ImmutableHeaders => f.write_str("Headers are immutable"),
            Self::InvalidHeaderGuardTransition { from, to } => {
                write!(f, "Header guard cannot transition from {from:?} to {to:?}")
            }
            Self::BodyNotAllowed(method) => write!(f, "A request body is not allowed for {method}"),
            Self::StreamingBodyRequiresDuplex => {
                f.write_str("A streaming request body requires duplex mode 'half'")
            }
            Self::BodyAlreadyConsumed => f.write_str("Request body has already been consumed"),
            Self::BodyAlreadyUsed => f.write_str("Body has already been used"),
            Self::BodyNotCloneable => f.write_str("Body cannot be cloned in its current state"),
            Self::BodyDecode(error) => write!(f, "Body decoding failed: {error}"),
            Self::BodyJson(error) => write!(f, "Body JSON parsing failed: {error}"),
            Self::BodyFormData(error) => write!(f, "Body form-data parsing failed: {error}"),
            Self::KeepaliveBodyTooLarge { limit } => {
                write!(f, "Keepalive request body exceeds {limit} bytes")
            }
            Self::SchedulerClosed => f.write_str("Request scheduler is closed"),
            Self::Aborted => f.write_str("Request was aborted"),
        }
    }
}

/// Implements the standard error trait for `RequestError`.
impl std::error::Error for RequestError {}
