# Net crate: gaps against the Fetch Standard

Steps 1 and 2 of the Fetch engine plan now separate complete internal
responses from filtered public views and complete the shared guarded header
model. Public responses use an owned status code and guarded header list, hide
cookie headers, apply basic/CORS/opaque exposure, and enforce the supported
null-body rules. The detailed audit below records the wider unfinished Fetch
algorithms; see `fetch-engine-contract.md` for the current supported subset and
capability errors.

Status: audit of the implementation as of 2026-11-23, including the current
`crates/net` implementation, browser composition, and the HTTP-cache plan
updates. Body ownership and streaming claims below describe the current
compiled implementation.

This report compares `crates/net` with the [WHATWG Fetch Living Standard](https://fetch.spec.whatwg.org/), last updated 2026-10-19. It evaluates the networking crate as a browser-facing Fetch implementation, not merely as an HTTP client. A field or enum is counted as implemented only when it changes observable behavior at the appropriate policy boundary.

The crate currently provides an HTTP(S) transport with a Fetch-shaped request model: environment-based relative URL resolution, structured HTTP(S) origins, guarded ordered request headers, replayable and one-shot request bodies, automatic body metadata and `Origin`/`Referer` preparation, filtered streamed responses, controller-owned redirect handling, abort signaling, connection pooling, keepalive body-size checking before rejecting unsupported keepalive execution, and a small in-memory cache. Browser-context requests require a `RequestPolicyService`. The crate is not yet Fetch-compatible for the full request/response algorithms. The dispatcher recognizes
`http`, `https`, `data`, `blob`, `file`, `byui`, and `about`. `data:` is
engine-owned and currently decodes percent-encoded and base64 payloads;
`blob:`, `file:`, and `byui:` resolve through installed browser-owned providers
and reach the shared response pipeline; the engine-owned `about:blank` case is
implemented while other `about:` URLs remain unsupported.

The controller also accepts an optional `NetworkObserver`. It receives
best-effort request-preparation, cache, preflight, queue, transport, redirect,
response-finalization, completion, and failure events shared across controller
clones. The public phase enum reserves abort reporting, but the current
cancellation branch does not emit that phase.

## Summary

| Area                        | Current state                                                                                                                                                                                                                                    | Gap severity |
| --------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------ |
| URL and scheme fetch        | HTTP(S), relative URLs, `data:`, provider-backed `blob:`, authorized `file:`, `byui:`, and `about:blank` fetch work; other `about:` URLs are rejected                                                                                            | Medium       |
| Request headers and methods | Method validation, request/no-CORS guards, internal generated-header channels, and response filtering exist; later redirect/header rules remain                                                                                                  | Medium       |
| Request and response bodies | Authoritative buffered/streaming `Body`, helpers, metadata, fallible cloning, bounded teeing, and null-body handling exist in the committed slice; JavaScript conversion, keepalive lifetime, and the in-progress body ownership refactor remain | Medium       |
| Credentials and cookies     | Browser composition has a profile/top-level-site partitioned cookie store with host/domain/path/secure/SameSite/expiry matching and profile-owned persistent records; TLS client certificates and HTTP authentication remain absent                  | High         |
| CORS and response tainting  | Simple and preflighted CORS checks, URL-list-derived redirect taint, a partitioned preflight cache, and filtered views exist on every HTTP redirect hop; browser-generated headers participate in the same per-hop preflight decision, while browser policy values remain partial | High         |
| Redirects                   | Controller follows validated HTTP(S) redirects with per-hop policy, credentials, origin/referrer transitions, cache lookup, and `follow`, `error`, and `manual` modes; broader browser subsystems remain partial                                  | Medium       |
| HTTP cache                  | Process-local bounded cache with network-key-derived partitions, `Vary` variants, validators, revalidation, stale extensions, cache modes, and invalidation; durable persistence and complete shared HTTP admission/freshness policy remain absent | High |
| Fetch policy integrations   | Browser-context requests require `RequestPolicyService`; browser document policies and configurable CSP `connect-src` enforce a conservative CSP subset, mixed content, Upgrade Insecure Requests, CORP, and destination-aware MIME/nosniff checks. Bounded SHA-2 Subresource Integrity verification and in-memory worker interception are integrated; response-delivered policy installation and durable worker lifecycle remain later work | Critical     |
| Cancellation and lifecycle  | Basic abort signal and broad best-effort lifecycle observer events work, but Fetch controller state, abort reasons, body timing, and abort-event reporting are absent                                                               | Medium       |
| Fetch API surface           | Rust `Request`, filtered `Response`, guarded `Headers`, shared `Body`, response cloning, and body helpers exist; complete JavaScript bindings remain                                                                                             | High         |
| Scheduling and transport    | HTTP/2, compression, pooling, priority mapping, and lifecycle diagnostics are available; scheduler ordering, body timing, and HTTP/3 are absent                                                                                          | Low/Medium   |

## Detailed gaps

### 1. URL parsing and scheme fetch

**Evidence:** [`RequestPolicy::validate_request`](../src/policy/request.rs)
resolves parseable relative references through
[`FetchEnvironment::base_url`](../src/api/request/context.rs) and classifies
`http`, `https`, `data`, `blob`, `file`, `byui`, and `about` through
`FetchScheme`. [`RequestController::fetch`](../src/engine/execute.rs) prepares
the URL and dispatches through [`fetch_scheme`](../src/engine/schemes/mod.rs).

Engine-owned `data:` fetching currently parses percent-encoded and base64
payloads, assigns a generated content type, creates a status-200 internal
response, and uses the shared response/body exposure path. Provider-neutral
resource results plus `BlobProvider`, `FileProvider`, and `PageProvider` are
public APIs in [`api/providers`](../src/api/providers/mod.rs), and
`SchemeProviders` is stored by the controller. The installed `blob:`, `file:`,
and `byui:` providers are invoked exactly once and their resources are
validated and finalized through the shared response path. Absent matching
providers return `MissingProvider`. The engine-owned `about:blank` case is
handled directly; every other `about:` URL returns `UnsupportedFeature`.

Relative URLs and HTTP(S) origins work, and opaque origins are representable.
The HTTP controller updates the URL list/current URL through its redirect loop;
provider-assigned origins and local-scheme URL-list, credential, body, and
filtering semantics are covered for the current provider-backed handlers;
remaining work is browser-owned blob lifecycle and provider edge-case coverage.

**Required work:** finish the remaining `data:` edge cases, expand provider
conformance coverage for the composed `byui:` and authorized `file:` paths,
and add browser-owned blob registry/lifecycle integration. URL-list/current-URL
tracking, provider metadata validation, shared finalization, provider
resolution, stream cancellation, failure, and body-drop cleanup are implemented
for the current local handlers.

Browser-owned blob URL registry, revocation, and lifecycle integration remain
deferred.

### 2. Request methods and header guards

**Evidence:** [`Request::new` and `set_method`](../src/api/request/definition.rs) normalize and validate methods; [`Headers`](../src/api/headers.rs) has request, no-CORS request, response, immutable, and unrestricted guards; transport converts the permitted list in [`ReqwestTransport::send`](../src/transport/reqwest.rs).

Fetch normalizes the standard methods, rejects forbidden methods such as `CONNECT`, `TRACE`, and `TRACK` at request construction, and applies request-header guards, forbidden request-header filtering, CORS-safelisted checks, and no-CORS restrictions. The implementation keeps generated `Origin`, body metadata, `Referer`, cookie, and browser-service headers in an internal transport channel rather than mutating caller headers. Browser services can generate destination- and client-context-dependent headers independently for every redirect hop; their CORS-unsafe names are included in the matching preflight request, while Fetch-owned origin, referrer, body, cookie, and preflight fields cannot be replaced. Transport-owned headers remain with Reqwest.

The ordered multimap shape and mutation guards now support immutable exposed response headers. The internal response retains `Set-Cookie`, while the public view removes it. Duplicate combination, ordering, cookie separation, guard transitions, and the supported CORS exposure rules are implemented.

**Required work:** connect the browser service hook to the browser's complete user-agent identity/language and Fetch Metadata policy, and expand redirect-sensitive header policy as those integrations land. Header construction, mutation guards, duplicate combination, cookie separation, internal channels, and response filtering are no longer gaps in this audit.

### 3. Request bodies and body lifecycle

**Evidence:** [`Body`](../src/api/body/mod.rs) now backs request input plus buffered and streaming response bodies. It supports replayable bytes, text, URL-encoded bytes, blob-like bytes, one-shot bytes, and one-shot streams, with known-length, content-type, locking, and consumption metadata.

The Fetch Standard's `BodyInit`/body algorithms support strings, URL-encoded
data, `FormData`, `Blob`, `ArrayBuffer`/typed arrays, and streams. The crate
now has streaming request input, text and URL-encoded constructors, blob-like
bytes, `FormData` serialization/parsing for supported URL-encoded and
multipart forms, automatic content-type metadata, known-length tracking,
body-used errors, `bytes`, `array_buffer`, `text`, `blob`, `json`, and
`form_data` helpers, rejection of bodies on `GET`/`HEAD`, and null-body
handling for `HEAD` plus supported null-body status codes.

The Rust boundary now has fallible body/response cloning, bounded stream teeing,
typed-array byte constructors, explicit half-duplex validation, and a public
body lifecycle status. Typed-array/JavaScript conversion still belongs in
`webapis`, and keepalive aggregate quotas remain browser lifecycle work.
`CONNECT` is forbidden during request construction, so no successful CONNECT
response enters the current engine. The provider stream variant is defined, and the
blob, file, and page handlers exercise it; stream cancellation, failure, and
unread/partial body-drop cleanup are covered for that provider boundary.

**Required work:** define the Rust-to-JavaScript body conversion boundary and
add aggregate keepalive quotas when keepalive lifetime support is integrated.

### 4. Credentials, cookies, and authentication

**Evidence:** [`CookieService`](../src/api/services.rs) supplies cookie selection and storage decisions for browser-context requests. The controller calls those methods only when the credentials mode permits credentials. The engine itself has no durable cookie store. `FetchEnvironment` carries an optional `NetworkPartitionKey`, while `CachePartitionService` receives an opaque browser/storage-owned cache partition identity.

Fetch credentials include cookies, TLS client certificates, and HTTP authentication entries. The engine delegates cookie matching, persistence, and policy to its provider; it does not implement those rules. TLS client certificate selection and HTTP authentication entries are still absent. `omit`, `same-origin`, and `include` now determine whether provider credential methods are invoked.

Browser composition now uses a profile-namespace and top-level-site-partitioned
cookie store. It parses separate `Set-Cookie` fields after response approval,
matches host-only/domain/path/secure/SameSite rules at selection time, prunes
expired records, and provides profile-owned persistent records while retaining
session-only records in memory. `net` continues to gate both selection and
storage on credentials mode and CORS approval. Remaining credential work is
TLS client-certificate and HTTP-authentication selection, plus integrating a
durable cookie persistence and a standards-aware durable HTTP cache.

The browser integration suite additionally loads a cookie-setting document and
proves that its same-origin stylesheet, script, image, and API request share
the runtime's profile and top-level-site partition. This closes the supported
browser-capability composition slice; the remaining items above are broader
credential and durable-cache work.

### 5. CORS, no-CORS, and response filtering

**Evidence:** [`CorsChecker::response_type`](../src/policy/cors.rs) enforces same-origin and simple CORS checks; [`RequestController::ensure_cors_preflight`](../src/engine/preflight.rs) performs per-hop preflight and caches permissions; [`InternalResponse::expose`](../src/api/response/view.rs) constructs a filtered view before callers see headers or body.

The implementation sends credential-free preflight `OPTIONS` requests,
validates credentialed grants against the original request, parses method,
header-name, and max-age permissions, and stores them in a controller-owned
cache partitioned by browser cache key, serialized origin, URL, and credential
capability. Preflight is re-evaluated at each redirect hop, including a
redirect-tainted `null` origin. Redirect taint is derived from the complete URL
list as same-origin, same-site, or cross-site using schemeful registrable-domain
comparison. A tainted chain cannot regain same-origin credentials or skip CORS
preflight/response filtering by returning to its initial origin. Failed
preflighted fetches invalidate only matching cache entries. Target-aware
`Origin` generation applies request mode, method, redirect taint, downgrade,
and referrer policy. `SameOrigin` fails closed before following a cross-origin
redirect, and `NoCors` produces an opaque view.

Basic, CORS, and opaque views now filter headers and metadata. CORS exposure
parsing covers safelisted names, explicit lists, wildcard credentials rules,
duplicates, and malformed metadata. Opaque-redirect construction is now
present for manual HTTP redirects, and `fetch_response` normalizes pre-exposure
failures to the immutable network-error response while preserving typed errors
through `fetch`. `data:`, `blob:`, `file:`, and
`byui:` use the shared
finalization path, including provider-supplied origins, opaque-origin behavior,
cookie/cache exclusion, and response filtering. The current local-scheme
handlers all have focused response and lifecycle coverage; browser-owned file
access remains deliberately restricted to authorized top-level navigation.

Focused conformance coverage now verifies that an opaque local `data:` origin
is rejected before response policy or exposure, a CORS-approved response keeps
a later body-stream failure typed, and a redirect target that denies preflight
never receives the actual request. Shared response finalization, fail-closed
provider-origin validation, and the net-owned CORS algorithms are implemented.
Browser identity/language, Fetch Metadata, cookies, and authentication remain
browser integrations rather than CORS gaps.

### 6. Redirect handling

**Evidence:** [`ReqwestTransport::new`](../src/transport/reqwest.rs) disables automatic redirects, and [`RequestController::fetch_http`](../src/engine/schemes/http.rs) owns the redirect loop. The controller resolves `Location`, explicitly limits targets to HTTP(S), caps redirects at 20, tracks the URL list/current URL/count, applies Fetch method/body changes, strips sensitive headers on origin changes, and supports `follow`, `error`, and opaque `manual` results. 307/308 redirects reject non-replayable request bodies.

Every followed hop now repeats request authorization, simple CORS response validation, browser response approval, credential-gated cookie lookup/storage, and cache matching using the current method and URL. Network redirects disable further service-worker interception, redirect-tainted requests serialize their origin as `null`, redirect responses can update the referrer policy, and manual redirects pass through common approval before exposure. Malformed, credential-bearing, and non-HTTP(S) targets fail closed with `RedirectFailure`.

**Required work:** integrate future same-site cookie, shared/durable HTTP-cache, mixed-content, and other browser-security facilities through the existing per-hop boundary as those facilities are implemented. These are subsystem gaps rather than missing redirect-loop dispatch.

### 7. HTTP cache and cache modes

**Evidence:** [`ResponseCache`](../src/cache/memory/cache.rs) stores bounded,
partitioned response variants, selects validators, merges `304` metadata, and
can invalidate unsafe-request targets; [`RequestController::fetch_http`](../src/engine/schemes/http.rs)
selects cache-mode behavior for each HTTP hop.

The Fetch HTTP-network-or-cache algorithm relies on an HTTP cache, cache partitioning, freshness, validators, and revalidation. `net` owns the transport-independent cache algorithm/capture boundary while browser and storage integrations supply partition identity and may replace the process-local backend. The current cache is process-local and uses a bounded structured identity: provider-supplied partition, method, normalized URL with fragment removal, credential mode and eligibility, request mode, redirect taint, and authorization presence. Browser partitions are derived from the request's network partition key; a missing partition selects `no-store`. Authorization values are never retained, and effective outgoing authorization excludes a response from storage. Configured primary-entry and aggregate-body-byte budgets evict least-recently-used entries, and insertion prunes stale data. Within each key it stores multiple response variants and matches the original values of the response's `Vary` request headers; `Vary: *` responses are not stored, and a changed `Vary` field set replaces older variants. Each cache entry owns one stored-response representation and shares immutable buffered bytes with served body views. Explicit freshness uses `Date`, `Expires`, `Age`, `max-age`, `no-store`, and `no-cache` through a test-controlled clock, with a conservative `Last-Modified` heuristic when no explicit lifetime exists; reused responses receive a regenerated `Age`. Validators are retained for stale and `NoCache` revalidation; successful `304` responses replace supplied stored fields, remove stale warnings, refresh validators and freshness, and remove entries made uncacheable by `Vary: *` or `no-store`. Unsafe requests invalidate matching representations in their active partition. Partial `206` responses are rejected until range-aware completeness tracking is implemented.

`NoCache` revalidates a matching entry when it has a validator. Validation `Set-Cookie` fields are delivered once to cookie storage, while an approved raw validation-header hook supports other browser-owned effects without retaining them for cache hits. `Default` serves a stale response inside `stale-while-revalidate` while one matching variant refreshes in the background, and it can return stale data inside `stale-if-error` for transport and 5xx failures. `must-revalidate` and `no-cache` disable both stale extensions. The private partitioned cache parses `public`, `private`, `immutable`, and `s-maxage`; those shared-cache directives do not change its admission or normal fresh-response behavior. `Reload` and `NoStore` add `Pragma: no-cache` and `Cache-Control: no-cache` only when absent, while `NoCache` adds `Cache-Control: max-age=0` only when absent, matching Fetch's request-header preparation algorithm. `ForceCache` and same-origin `OnlyIfCached` return any `Vary`-matching stored representation, including stale entries that otherwise require revalidation; `OnlyIfCached` misses return a Fetch network error without network I/O. Cached redirects are stored and followed for cache hits, including `OnlyIfCached`. The Rust API returns `NetworkError` for invalid `only-if-cached` use, while the JavaScript binding surfaces the construction-time `TypeError` required by Fetch. Cache entries are buffered after clean body completion, which is a product choice rather than the standard cache algorithm.

**Required work:** decide whether this crate owns a real HTTP cache or delegates to one, then complete richer heuristic/shared-cache freshness policy, complete HTTP admission and invalidation rules, and durable storage.

### 8. Referrer, origin, and request context

**Evidence:** [`Referrer::Client`](../src/api/request/definition.rs) now resolves through `FetchEnvironment.referrer`, and [`referrer_value`](../src/api/request/definition.rs) applies the configured reduction policy. [`Origin`](../src/api/request/origin.rs) is structured and can parse/serialize HTTP(S) tuple origins or represent opaque origins; [`Request::fetch_headers`](../src/api/request/definition.rs) derives an internal `Origin` header when required.

The referrer-policy enum and explicit/client referrer reduction logic are present, and same-origin comparison is available for structured origins. HTTP redirects preserve the request origin, derive same-origin, same-site, or cross-site redirect taint from the URL list, serialize tainted origins to `null`, enforce strict same-origin targets before transport, and use the structured origin and taint for credentials and CORS decisions. The crate does not yet connect cross-site redirect taint to provider-owned SameSite cookie rules.

**Required work:** connect schemeful-site computation to provider-owned cookie policy and future security integrations, then centralize the remaining origin/referrer derivation before request headers are finalized.

### 9. Security and browser integration hooks

**Evidence:** Browser-context requests require [`RequestPolicyService`](../src/api/services.rs), while response authorization and service-worker decisions use their own focused capabilities. Malformed integrity metadata, navigation fetch, and keepalive lifetime are rejected before transport. Supported SHA-2 integrity metadata buffers a bounded terminal body and verifies it before exposure, cookies, client hints, or cache capture. A service worker may return a browser-owned response, continue to network, or refuse before HTTP cache, cookie, or transport work; worker responses use the shared response policy and filtering path.

The browser now supplies document-owned CSP source-list checks, HTTPS mixed-content
blocking, CORP and script/style MIME/nosniff checks through those services. The
network layer retains `FetchEnvironment.document_policy` across clones and redirects,
and applies `upgrade-insecure-requests` before validating initial and redirect
URLs. Browser composition propagates the final document policy to subresources
and script fetches; web-authored request options cannot override it. Script
Location requests apply the inherited URL upgrade before browser navigation.
Full inherited navigation-policy lifecycle across browser UI navigation remains
outside this subset. See the
[supported browser policy subset](../../browser/src/document_policy.rs), including
conservative denial for unsupported enforcement directives and nonce/hash-based
inline authentication. Full CSP semantics, report delivery, body sniffing and
Cross-Origin-Embedder-Policy remain incomplete.

- response-delivered Content Security Policy installation;
- durable service-worker installation, lifecycle, and worker-runtime behavior;
- Fetch Metadata request headers and navigation/client context;
- `keepalive` lifetime/quota enforcement and deferred fetch;
- a standards-aware durable HTTP cache;
- offline/network-state integration;
- TLS client certificates and HTTP authentication entries;
- timing information for Resource Timing/Navigation Timing and server timing;
- early hints and response lifecycle callbacks.

Feature 4.4 adds another explicit integration boundary. `net` owns only the
provider-neutral `SchemeResource`/`SchemeBody` representation and provider
traits. Browser/storage/security owners provide authorized file access and
sandbox policy plus registered `byui:` page lookup. Blob registry and
revocation ownership are intentionally deferred. The browser executable now installs its browser-owned
`byui:` provider and concrete authorized `file:` provider through
`RequestController::builder`, and also installs the browser's current
`BrowserFetchCapabilities` implementation. Blob registry/lifetime ownership and
durable browser policy remain outside `net`. Provider errors, provider-assigned origins, metadata
validation, exact-once provider selection, and cancellation/lifetime behavior
are implemented for the blob, file, and page paths and covered by focused
scheme tests; browser-wide policy implementations remain outside `net`.

`Config.max_keepalive_body_size` checks the known body length, but every
keepalive request currently fails with `UnsupportedFeature` before network I/O,
including an in-quota request, until lifetime handling exists. Integrity still
fails explicitly. Navigation is currently permitted only for the authorized
`file:` provider path; other navigation fetches fail explicitly. The browser's
current `BrowserFetchCapabilities` supplies partitioned cookie selection and
`Set-Cookie` storage through a profile-owned record store, plus session-owned
service-worker matching by scope and top-level-site partition. Browser policy,
durable cache state, worker installation/lifecycle,
diagnostics, and scheme-provider inputs remain outside this crate.

### 10. Cancellation and fetch lifecycle

**Evidence:** [`AbortSignal`](../src/api/cancellation.rs) is an atomic boolean plus notification, and transport/response streaming maps it to `RequestError::Aborted` in [`ReqwestTransport::send`](../src/transport/reqwest.rs) and [`Body::from_stream_with_signal`](../src/api/body/mod.rs).

Basic cancellation is implemented, including provider resolution and returned
provider streams: abort drops a pending provider future, terminates a provider
body with `RequestError::Aborted`, and body failure or drop releases its stream.
The blob, file, and page suites cover those lifecycle paths. Fetch controllers
still do not distinguish ongoing, terminated, and aborted states, preserve a
serialized abort reason, expose lifecycle callbacks, or provide
timing/reporting hooks. Cancellation during a redirect, cache revalidation,
cookie processing, or body capture is not modeled as a complete Fetch
algorithm state transition.

### 11. Response representation and Fetch API behavior

**Evidence:** [`Response`](../src/api/response/types.rs) exposes filtered status, URL, headers, response type, and body. The private internal representation retains full transport metadata. The crate still exports Rust structs and a stream, not JavaScript Fetch interfaces.

Remaining response work includes full redirect URL-list accuracy and the
JavaScript response constructor/binding surface. Rust responses have fallible
cloning, bounded stream teeing, `ok`/body-presence helpers, and a filtered
network-error constructor. `Body::array_buffer`,
`Body::form_data`, and `Body::json` exist for the supported Rust subset, but
their JavaScript-facing conversion belongs to `webapis`. Local scheme response
construction, provider metadata validation, and shared finalization are
implemented for the current provider-backed handlers. The supported Rust
subset and limitations are stated in
`fetch-engine-contract.md`.

### 12. Scheduling and transport coverage

**Evidence:** [`Request::transport_priority`](../src/api/request/definition.rs) maps Fetch low/auto/high priority to scheduler priority classes, but [`RequestScheduler::submit`](../src/scheduling/scheduler.rs) still receives `_priority` and never reorders admission. Reqwest is configured for Rustls, HTTP/2, compression, pooling, and a custom user agent in [`ReqwestTransport::new`](../src/transport/reqwest.rs).

The semaphore provides concurrency admission, and Fetch priority now reaches the scheduler boundary, but it still has no effect on ordering. Lifecycle events cover decision points, response headers, and aborts after preparation, but not body timing; an abort before preparation has no prepared-request event. There are no per-origin/host limits, network partition-aware connection pools, connection timing records, proxy policy, offline mode, or HTTP/3 transport. These are not all required for a minimal HTTP(S) Fetch subset, but they are gaps from the browser-wide behavior described by the standard and the crate's stated browser boundary.

### 13. Scheme-provider contract and local response lifecycle

**Evidence:** [`SchemeProviders`](../src/api/providers/mod.rs) holds optional,
thread-safe `BlobProvider`, `FileProvider`, and `PageProvider` capabilities;
[`RequestController::builder`](../src/engine/controller.rs) with its
`with_scheme_providers` setter installs them;
[`SchemeResource`](../src/api/providers/body.rs) carries the
provider-neutral URL, status, headers, origin, media type, and body; and
[`InternalResponse::from_scheme_resource`](../src/api/response/view.rs)
converts that data into the private response representation.

The boundary is present and the blob, file, page, and `about:blank` slices are implemented.
The provider API
defines stable categories for missing resources, revoked blobs, denied files,
provider I/O failure, malformed metadata, and invalid origins. Conversion
validates scheme-compatible URLs, provider metadata, and origin policy before
exposure. The handlers invoke only their matching installed providers, while
the engine-owned `about:blank` handler invokes none. Other `about:` URLs are
rejected. The browser installs its `byui:` and authorized `file:` providers
plus its current focused browser capability implementation. Blob storage/registry
ownership and durable policy services remain outside `net`.
Provider resolution and streams observe request cancellation, and focused
tests cover pending-resolution abort, stream abort/failure, and unread or
partially read body drop.

**Required work:** expand the recording-provider conformance matrix across the
currently composed `byui:` and `file:` providers, while retaining the generic
`blob:` contract tests until browser blob ownership is scheduled.

## Recommended implementation order

1. Expand `data:`, `byui:`, `file:`, and `about:blank` edge-case and provider-isolation coverage.
2. Implement credentials/cookie policy and strict same-origin/CORS/no-CORS response filtering across HTTP and local schemes.
3. Complete per-hop redirect CORS/security and credential policy.
4. Complete shared-cache policy if a standards-aware durable cache backend is added or adopted.
5. Complete JavaScript body conversion semantics on top of the explicit Rust fork/tee API.
6. Resume browser-owned `blob:` lifecycle integration when its registry owner is scheduled.
7. Add streaming integrity, keepalive, durable service-worker, response-delivered policy, and timing hooks as the surrounding browser subsystems become available.

## Suggested regression-test matrix

At minimum, add tests for:

- forbidden methods/headers and no-CORS header filtering;
- same-origin, cross-origin simple CORS, failed CORS, credentialed CORS, and preflight caching;
- opaque and opaque-redirect responses;
- cookie `Set-Cookie` persistence, matching, expiry, SameSite, and credentials modes;
- redirect `follow`, `error`, and `manual`, including method/body rewriting and 20-hop limits;
- cache `default`, `no-store`, `reload`, `no-cache`, `force-cache`, and `only-if-cached`, including freshness, validators, and revalidation;
- `HEAD`, null-body statuses, body errors, cancellation reasons, SRI success/failure, and keepalive quotas;
- `data:`, `file:`, `byui:`, allowlisted `about:`, and unsupported-scheme behavior;
- generic `blob:` provider contract behavior; browser blob URL creation and
  registry lifecycle remain future work;
- provider absence, missing/revoked resources, denied access, malformed metadata, invalid origins, exact-once selection, and unrelated-provider/network exclusion;
- local-scheme cookie/cache exclusion, response filtering, empty/readable/null bodies, and cancellation during provider resolution or body streaming.
