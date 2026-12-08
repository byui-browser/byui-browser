# ADR 0002: Browser identity and Chrome-equivalent request headers

- **Status**: Proposed
- **Date**: 2026-12-08
- **Deciders**: Networking Team, plus the three-engineer review the ADR process requires (pending)

## Context

Navigating to `https://www.google.com/` returned Google's legacy "basic
HTML" homepage (a `gbv=1` hidden input, `<input class="lst" name="q">`, an
ISO-8859-1 body of about 89 KB) instead of the modern page (a `<textarea
name="q">`, about 235 KB), although `common::USER_AGENT` claims Chrome 142.

We compared header sets with curl against the live site:

| Request headers | Result |
| --- | --- |
| No `User-Agent` / curl's default | basic |
| `User-Agent: byui-browser/0.1`, even with Chrome's `Accept`, `Sec-CH-UA*`, `Sec-Fetch-*`, `Upgrade-Insecure-Requests` | basic |
| `User-Agent: Chrome/142.0.0.0` alone, or `Mozilla/5.0` alone | basic |
| `common::USER_AGENT` (Chrome-compatible, ending in `byui-browser/0.1.0`), no other headers | modern |
| The same UA without the `byui-browser/` token | modern |
| The same UA with any combination of `Accept`, `Sec-CH-UA*` (including a `byui-browser` brand), `Sec-Fetch-*`, `Accept-Language`, HTTP/1.1 vs HTTP/2, `Accept-Encoding: identity` | modern |

The `User-Agent` alone decides. The net crate's transport default was
correct, but the browser's `BrowserFetchProfile::default()` generated a
per-hop `User-Agent: byui-browser/0.1` that replaced it on every request the
browser made, so every page saw a product-only identity. The same profile
also hard-coded `Accept-Language: en-US,en;q=0.9` instead of the user's
locale.

## Decision

1. All HTTP requests send `common::USER_AGENT`. The browser profile defaults
   to it and to `common::locale::user_accept_language()`.
2. The `byui-browser/<version>` product token stays at the end of the
   User-Agent, as Edge and other Chromium-based browsers append theirs. The
   evidence shows it does not trigger legacy pages. The product is also named
   as a brand in `Sec-CH-UA`, next to `Chromium` and a GREASE brand.
3. Requests carry the headers Chromium sends:
   - Fetch adds a destination-specific `Accept` when the caller sets none
     (`net::fetch_metadata::default_accept`). The document value omits
     signed exchanges, which we do not support.
   - `Sec-CH-UA`, `Sec-CH-UA-Mobile`, and `Sec-CH-UA-Platform` go to
     potentially trustworthy URLs.
   - `Upgrade-Insecure-Requests: 1` goes on navigations.
   - `Sec-Fetch-Site/Mode/Dest/User` go to potentially trustworthy URLs.
     Typed navigations are marked browser-initiated, so they report
     `Sec-Fetch-Site: none` and `Sec-Fetch-User: ?1`.
   - `Accept-Encoding: gzip, deflate, br, zstd` comes from reqwest, which
     also decodes all four.
4. HTML documents decode by BOM, then the `Content-Type` charset, then a
   `<meta>` prescan, then UTF-8 (`net::html_encoding`).

## Consequences

- Sites that branch on the User-Agent get their modern markup, which
  exercises more of the JS, DOM, and layout engines.
- The identity constants, the brand list, and the Chromium major version live
  in one place (`common::user_agent`). Raising the claimed Chromium version
  is a one-line change.
- Limitations: the trusted page loader fetches element subresources in `cors`
  mode, so they report `Sec-Fetch-Mode: cors` where Chrome reports
  `no-cors`. A browser-initiated navigation stays `Sec-Fetch-Site: none`
  across cross-site redirects. High-entropy client hints are not sent.

## Alternatives considered

- **Drop the `byui-browser` token from the User-Agent.** Rejected: it does
  not affect Google's choice, and it keeps the browser identifiable in server
  logs the way other Chromium-based browsers are.
- **Move the product token only into `Sec-CH-UA`.** Rejected for the same
  reason. We still send it there as well.
- **Copy Chrome's headers byte for byte, including `Google Chrome` in the
  brand list and signed exchanges in `Accept`.** Rejected: we would claim a
  brand and a format we do not ship.
