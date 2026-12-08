# Sprint 5 Security & Storage Status

This document records the Security & Storage boundary and remaining integration
responsibilities for the Sprint 5 review. The implementation scope is limited to
`crates/security`, `crates/storage`, and their tests. Networking, Browser,
Web APIs, renderer, and UI files are owned by other teams and are not modified
by this work.

## Issue #450: URL-origin boundary

For HTTP(S) documents, Security uses the shared `url::Url` origin algorithm to
derive the tuple `(scheme, host, effective port)`. URL paths, queries,
fragments, and credentials do not change that tuple. Networking's request
origin helper consumes the same parsed URL components, so the two boundaries
have one interpretation of same-origin identity.

Security additionally handles document URLs that are outside Networking's
HTTP(S) request-origin boundary:

- `file:`, `data:`, `about:`, and unsupported document schemes receive fresh
  opaque identities.
- Hostful `byui:` documents receive internal tuple origins.
- `blob:` URLs inherit a tuple origin from their creator URL or become opaque
  when their creator is opaque.

These behaviors are covered by `crates/security/tests/origins.rs`.

## Issue #452: Permission lifetime and revocation

`PermissionPolicy` is in-memory and lasts as long as the browser-owned policy
object. This crate does not persist permission decisions or display prompts.
The browser integration layer owns the decision about session, tab, profile,
and browser-restart lifetime.

Permission behavior is fail-closed:

- Missing decisions are denied.
- Opaque origins remain denied even if a policy contains a grant.
- Renderer contexts re-check a bound policy for each new operation.
- Revocation records an explicit denial, so an existing context cannot fall
  back to an initially granted permission.
- A later explicit grant is required to restore access.
- An operation already authorized before a policy change is not retroactively
  cancelled by this crate; the browser/IPC owner must define cancellation if it
  is required.

## Issue #453: Storage ownership and restart lifecycle

The browser process chooses the persistent storage root and owns one
`PersistentOriginStorage` backend for its lifecycle. Renderer code should only
receive an authorized storage handle and must not choose a filesystem path.

`OriginStorage` is the session-scoped in-memory implementation; dropping it
discards its values. `PersistentOriginStorage` publishes complete synchronized
snapshots, and opening the same browser-owned root after shutdown models a
browser restart. A corrupt newest snapshot falls back to the newest valid
snapshot for that same origin. If publishing fails, the prior in-memory area is
restored.

`SharedStorage` serializes access for multiple bindings. Browser profile
deletion, shutdown ordering, and the renderer bridge remain integration-owned
follow-up work and are recorded here without changing those crates.

## Issue #454: Contract coverage

The public storage contract tests cover:

- `getItem`, `setItem`, `removeItem`, `clear`, length, and key enumeration;
- same-origin sharing and cross-origin isolation;
- fail-closed unknown, granted, denied, and revoked permission states;
- persistence across reopen and browser-restart modeling;
- corruption fallback and cross-origin leakage rejection; and
- quota failures remaining distinguishable from backend failures at the IPC
  boundary.

## Issue #455: Errors, integration path, and blockers

The in-scope error taxonomy is:

| Layer | Error | Boundary behavior |
| --- | --- | --- |
| Security | Invalid origin | Reject or map to an opaque browser document identity |
| Security | Permission denied | Stop before storage access |
| Security | Storage-key mismatch | Stop forged or cross-origin key use |
| Storage | I/O or corrupt record | Return backend unavailable across IPC without leaking details |
| Storage | Quota exceeded | Preserve a distinct quota result |

The intended integration path is:

`JavaScript storage API → browser/IPC bridge → Security authorization →
TrustedStorageKey → origin-partitioned StorageBackend`

The browser and Web API bridge must supply the renderer's trusted context and
browser-owned storage root. Those changes are outside this PR. The Security &
Storage crates expose the authorization, persistence, recovery, and error
contracts that bridge must use.
