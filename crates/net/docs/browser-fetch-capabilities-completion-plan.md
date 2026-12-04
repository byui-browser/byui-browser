# Plan: complete browser Fetch capabilities

Status: browser identity, language, Fetch Metadata headers, client-hint
opt-ins, and partitioned cookie selection/storage are integrated through the
browser-owned capability boundary. `net` now assembles browser-generated
headers once per validated HTTP hop and supports the persisted
`Sec-CH-Prefers-Color-Scheme` opt-in used by the browser loader. Cookies use a
browser-owned store keyed by profile namespace and top-level site; callers may
persist only non-session records and restore them before controller
construction. Session-owned service workers now match initial requests by
scope and top-level-site partition, and may return a browser-owned response
through the normal filtering and body-lifecycle path. Browser request policy
now enforces a configured CSP `connect-src` subset and blocks active mixed
content before browser capability work. Response policy rejects a malformed or
disallowed CORP field and `nosniff` script, worker, or stylesheet MIME mismatch
before response exposure. Secure-client HTTP subresources now
upgrade to HTTPS before request authorization, cache lookup, cookies,
preflight, or transport; redirects follow the same rule. Streaming SRI now
buffers a bounded terminal response before exposure and validates supported
SHA-2 metadata across transport, cache, provider, and service-worker paths.
Durable network-partition identity is now integrated through a browser/storage
owned registry. The final integration and documentation slice is complete:
browser page coverage exercises one shared runtime across a document, script,
stylesheet, image, and API request.

`net` remains the reusable Fetch algorithm owner. The browser, security, and
storage crates own persistent state and policy decisions. New browser behavior
must cross the existing typed services in `net`; do not add browser or
JavaScript state to the engine.

## Scope and completion rule

Each step is complete only when its supported behavior has focused regression
tests, its unsupported behavior fails at a documented boundary before an
unexpected network or storage side effect, and public Rust APIs document their
purpose, ownership, and limitations.

Run `cargo fmt --all`, focused tests for changed crates, and
`cargo clippy --all-targets -- -D warnings` for every completed slice.

## 1. Establish the capability contracts

1. Review the current service boundaries in `net::api::services` and keep
   cookie selection/storage, service-worker selection, request authorization,
   response authorization, and cache partition selection independently
   replaceable.
2. Record fail-closed behavior for an omitted provider, a denied provider
   decision, and a provider error. In particular, a matching service worker
   must not silently fall back to network when it refuses or fails to provide
   a response.
3. Define serializable browser-owned identities for cookie and cache
   partitions. Do not use an origin serialization alone where a network
   partition key is required.
4. Add only the minimal `net` contract changes required to carry a decision or
   response. Durable records, cookie parsing, policy evaluation, and worker
   registration stay outside `net`. The completed header boundary also keeps
   browser identity, language, Fetch Metadata, and client-hint fields separate
   from caller-controlled request headers.

Acceptance: a test double can independently provide, deny, or fail each
capability without changing Fetch ordering or leaking credentials into another
capability.

Completed integration: `RequestController` accepts a shared `ClientHints`
store, records secure document `Accept-CH` opt-ins, and sends the supported
`Sec-CH-Prefers-Color-Scheme` value on later same-origin requests. The current
implementation intentionally does not retry `Critical-CH`, process delegated
third-party hints, or process meta-based opt-ins; those remain documented
client-hints limitations rather than browser capability-completion work.

## 2. Replace the partial cookie jar — complete

1. Move cookie parsing and storage behind a browser/security-owned store whose
   key includes the browser profile and network partition identity.
2. Parse `Set-Cookie` without combining fields. Validate names, values,
   Domain, Path, Max-Age, Expires, Secure, HttpOnly, SameSite, and deletion
   semantics before committing any record.
3. Implement host-only and domain matching, path matching, secure transport
   rules, expiration pruning, deterministic send ordering, and replacement by
   the complete cookie identity.
4. Feed request context into selection so credentials mode, request site,
   top-level site, request method, and navigation/subresource status enforce
   SameSite behavior.
5. Persist cookie records and restore them safely at browser startup. Keep
   session-only records separate from persistent records.
6. Retain the existing Fetch ordering: select cookies after per-hop request
   authorization and before cache matching; process `Set-Cookie` only after
   response policy approval, including valid `304` response processing.

Tests:

- same-origin and cross-site credential modes, redirects, and CORS credential
  approval;
- host-only/domain, path, secure, expiry/deletion, replacement, and SameSite
  matching;
- separate top-level-site partitions cannot read or overwrite each other;
- denied policy, malformed fields, failed response policy, cache hits, and
  local-scheme fetches have no unintended cookie mutation.

Acceptance: authenticated multi-resource pages retain the correct cookie
state across controller recreation without cross-site or cross-partition
credential leakage.

Implemented boundary: the browser store accepts separate raw `Set-Cookie`
fields only after `net` response approval, keeps `HttpOnly` as browser-owned
metadata, and supplies a deterministic HTTP `Cookie` field only after `net`
has authorized credentials for the hop. It supports host-only and domain
cookies, paths, `Secure`, `SameSite`, `Max-Age`, a supported HTTP-date
`Expires` form, replacement, deletion, partition isolation, and persistent
record snapshots. Invalid fields and missing partitions have no storage side
effect. Disk I/O remains the browser profile/storage owner's responsibility;
session records are intentionally excluded from snapshots.

## 3. Add service-worker matching and execution — complete for the session slice

1. Define a browser-owned registration store with scope, active worker,
   profile/partition identity, lifecycle state, and revocation/removal rules.
2. Implement scope matching for the initial request only. Preserve the Fetch
   rule already modeled by `net`: followed network redirects bypass renewed
   service-worker interception.
3. Replace the binary decision with a typed result capable of carrying a
   browser-owned worker response, a network decision, or a stable refusal.
   Design this change before modifying controller execution.
4. Route a worker-produced response through the same internal response
   validation, filtering, diagnostics, and body-lifecycle path as a network
   response. Do not expose raw worker or JavaScript types through `net`.
5. Keep unmatched requests on the current network path. A matched worker that
   cannot provide a permitted response must fail closed.

Tests:

- no registration, matching and non-matching scope, disabled worker mode, and
  lifecycle removal;
- intercepted response filtering, cancellation, errors, and body ownership;
- redirects prove exactly one initial matching decision and no reinterception;
- worker failure and denial prove no transport, cookie, or cache side effect
  occurs before the documented decision point.

Acceptance: an application-shell page can serve a controlled response offline,
while unrelated URLs retain normal HTTP Fetch behavior.

Implemented boundary: the browser owns an in-memory registration store for a
profile namespace. Active registrations are scoped by same-origin URL path and
top-level-site partition; deactivation and removal affect future requests.
The longest matching scope returns either a browser-owned response, a network
decision, or a stable refusal. `net` invokes this decision once after initial
request authorization and before cache, cookie, or transport work. A worker
response passes normal response policy, filtering, diagnostics, cancellation,
and body handling, but deliberately does not enter `net`'s HTTP cache or
process `Set-Cookie`. Followed network redirects do not re-run matching.
Registration persistence, script installation, and asynchronous worker
lifecycle scheduling remain browser/storage-owned follow-up work.

## 4. Implement browser security-policy services

Implemented request-policy boundary: the security crate owns a typed CSP
`connect-src` subset (`'self'` and exact HTTP(S) origins), and browser
capabilities apply it on the initial request and every redirect hop before
service workers, cookies, cache lookup, preflight, or transport. The same gate
blocks HTTPS-to-HTTP scripts, styles, and workers. A `'self'` source and lock
failures fail closed when client identity is unavailable. Images, media,
document navigation, URL upgrading, CSP parsing, and response-delivered policy
installation remain intentionally outside this partial slice.

1. Extend the security-owned request-policy evaluator with destination-aware
   directives. The supported Upgrade Insecure Requests subset upgrades HTTP
   subresources from secure clients to HTTPS before initial and redirected
   hops. It preserves the caller URL and request headers while replacing the
   controller target, URL list, cache identity, and transport target. Document
   navigation upgrading remains outside this partial slice.
2. Response-policy evaluation for CORP and MIME type/nosniff is complete.
   The security crate accepts `cross-origin`, `same-origin`, and `same-site`
   CORP values; malformed or repeated values fail closed. `nosniff` requires a
   JavaScript MIME type for script/worker destinations and `text/css` for
   stylesheets. Images and documents are deliberately not MIME-sniffed by this
   subset. The browser applies this check through `ResponsePolicyService`
   before public exposure for transport, cached, revalidated, and service-worker
   responses.
3. Implemented streaming SRI verification: `sha256`, `sha384`, and `sha512`
   metadata is parsed before network work. A terminal response with integrity
   metadata is buffered up to `Config::max_integrity_body_size` before any
   body, cookie, client-hint, or cache side effect is exposed. A malformed
   digest, body error or abort, size-limit overflow, or mismatch fails closed.
   This supported slice deliberately trades streaming for bounded, verified
   delivery; unrecognized algorithms and metadata options remain unsupported.
4. Ensure response-policy checks apply consistently to transport responses,
   cache hits, revalidated responses, provider responses where applicable,
   and service-worker responses.

Tests:

- CSP allowed/blocked resource destinations and redirect targets;
- active mixed content block, upgrade behavior, and no downgrade bypass;
- CORP and MIME/nosniff success and rejection for script, style, image, and
  document destinations, including cached and service-worker response paths;
- SRI valid digest, mismatch, malformed metadata, aborted body, and oversized
  verification behavior;
- every denial proves no public response or post-denial storage mutation.

Acceptance: blocked subresources cannot reach transport or execution, and
accepted responses are validated before page code can consume them.

## 5. Make partition identity durable

1. Define a versioned partition record owned by browser/storage. It must
   identify the browser profile and top-level-site context without retaining
   credentials inside `net` cache keys.
2. Replace the current process-local formatted string in
   `BrowserFetchCapabilities::cache_partition` with a stable opaque identity
   produced by the partition store.
3. Supply that same identity to the HTTP response cache and CORS-preflight
   cache. A missing identity must retain the current `no-store` behavior.
4. Persist and restore the partition mapping; define profile deletion and
   clear-data behavior that removes related cookies, cache records, and
   preflight permissions together.
5. Keep the process-local `net` cache backend until the separate durable
   HTTP-cache ownership decision is made. This step establishes only durable
   partition state, not a duplicate cache implementation.

Tests:

- controller recreation preserves partition identity for one profile/site;
- distinct profiles and top-level sites never share response-cache,
  preflight-cache, or cookie records;
- clearing a partition removes only its associated state;
- unavailable storage produces the documented no-store/fail-closed result.

Acceptance: browser-owned network state has stable, isolated partition
identity without making `net` responsible for persistence.

Implemented boundary: `storage::NetworkPartitionStore` records a versioned
profile namespace/top-level-site association and returns an opaque `np-*`
identity. Persistent browser runtimes restore this mapping from their
browser-owned data directory; standalone controllers use an explicit
in-memory store. `BrowserFetchCapabilities` supplies the same identity to the
HTTP response and CORS-preflight cache paths. A missing key, unavailable
registry, or registry error supplies no identity, preserving `net`'s existing
`no-store` behavior. Clearing one registry mapping makes only that partition's
process-local cache and preflight entries unreachable; the separate durable
HTTP-cache ownership decision still governs physical cache-record deletion.

## 6. Integrate and document the supported browser slice — complete

1. Compose the completed capability implementations in browser controller
   construction, while retaining focused builder setters for standalone `net`
   consumers and test doubles.
2. Keep `fetch-engine-implementation-plan.md`, the Fetch contract, standard
   gap audit, and test plan synchronized after each completed slice. Those
   documents now record the browser's origin-aware cookie implementation,
   per-hop identity/language and Fetch Metadata headers, and the client-hints
   integration; do not reintroduce wording that describes cookies or generated
   browser headers as no-ops.
3. Add end-to-end page tests that load a document plus script, stylesheet,
   image, and API requests under a shared profile and partition.
4. Before declaring the whole capability slice complete, run focused `net`,
   `browser`, `security`, and `storage` tests; then run the relevant workspace
   tests, formatting, and warnings-denied clippy.

Acceptance: the supported capabilities are documented at their public API
boundaries, page-level behavior is covered, and intentionally deferred
features have explicit typed failures rather than permissive fallbacks.

Completed integration: browser controller construction composes the completed
capabilities while standalone `net` builders retain their focused setters and
test-double seams. The browser integration suite loads a document that sets a
cookie and then verifies that the linked stylesheet, script, image, and a
same-origin API request all receive that shared browser state. The remaining
items in the Fetch engine plans are intentionally deferred standards and
transport work, not unfinished browser-capability integration.
