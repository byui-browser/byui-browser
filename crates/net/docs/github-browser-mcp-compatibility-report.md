# GitHub Browser MCP Compatibility Report

**Target:** `https://www.github.com`  
**Date:** 2026-12-08  
**Method:** `byui-browser-mcp` headless MCP server (`navigate`, then console inspection)

## Result

The BYUI Browser MCP server successfully loaded GitHub's document:

- Final URL: `https://github.com/`
- Title: `GitHub · Change is constant. GitHub keeps you ahead. · GitHub · GitHub`
- Parsed page: 146 links, 29 form controls, and 8,871 characters of visible text
- Page console: no JavaScript errors were recorded because external scripts did not load

GitHub's subresources failed before fetching because the engine rejects its
document security policy as unsupported. The MCP loader reported the same
failure for 49 observed resources: 23 stylesheets, 5 scripts, and 21 images.

## Unsupported feature observed by MCP

| Engine feature | GitHub use | Result |
| --- | --- | --- |
| Document security policy / Content Security Policy (CSP) | GitHub sends a CSP on the main document; the policy is attached to every stylesheet, script, and image request. | Every observed subresource request failed with `Unsupported Fetch feature: document security policy`. |

## Unsupported CSP directives in GitHub's policy

The browser accepts these directive names only: `default-src`, `script-src`,
`script-src-elem`, `script-src-attr`, `style-src`, `style-src-elem`,
`style-src-attr`, `img-src`, `font-src`, `connect-src`, `media-src`,
`worker-src`, `child-src`, `frame-src`, `object-src`,
`upgrade-insecure-requests`, `block-all-mixed-content`, `report-uri`, and
`report-to`.

GitHub's response policy additionally contains the following unsupported
directives, any one of which causes the engine to reject the complete policy:

| GitHub CSP directive | Status |
| --- | --- |
| `base-uri 'self'` | Unsupported |
| `form-action 'self' github.com gist.github.com …` | Unsupported |
| `frame-ancestors 'none'` | Unsupported |
| `manifest-src 'self'` | Unsupported |

## Impact

The HTML document is usable for text and link inspection, but GitHub cannot be
rendered or exercised faithfully: its CSS, JavaScript, and images are skipped.
This prevents analysis of Web APIs invoked by GitHub's external scripts. The
first required fix is complete handling (or safe acceptance) of the four CSP
directives above; a subsequent MCP run is needed to discover script-level
unsupported features.

## Evidence

- MCP navigation completed and logged each skipped subresource with the
  `document security policy` error.
- `crates/browser/src/document_policy.rs` rejects a policy when it contains a
  directive outside its supported allowlist.
- GitHub's response `Content-Security-Policy` header contains all four
  directives listed above.
