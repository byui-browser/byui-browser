//! Conservative document CSP, mixed-content, CORP and MIME enforcement.
//!
//! Enforced CSP headers intersect. Supported source directives are `default-src`,
//! `script-src`, `script-src-elem`, `script-src-attr`, `style-src`,
//! `style-src-elem`, `style-src-attr`, `img-src`, `font-src`, `connect-src`,
//! `media-src`, `worker-src`, `child-src`, `frame-src`, `object-src`, `base-uri`,
//! `form-action`, `frame-ancestors`, `manifest-src`, `navigate-to`, and
//! `require-sri-for`. CSP
//! `sandbox` is enforced for scripts, forms, and top-level navigation. Trusted
//! Types policies requiring `'script'` conservatively disable page-script
//! execution until DOM Trusted Types sinks are implemented. Sources support
//! `'none'`, `'self'`, `*`, schemes, and
//! HTTP(S) hosts with optional wildcard subdomains, ports and URL paths.
//! Legacy `plugin-types`, `reflected-xss`, and `disown-opener` directives are
//! accepted without effect because this browser has no plugin runtime, legacy
//! XSS filter, or auxiliary browsing contexts. `prefetch-src` is accepted
//! pending speculative-fetch support.
//! Inline text requires `'unsafe-inline'`, or a `nonce` attribute matching a
//! `'nonce-…'` source (which, like a hash or `'strict-dynamic'`, disables
//! `'unsafe-inline'`). Hash sources are not computed, so they never authorize
//! inline text. Script requests whose cryptographic nonce matches a
//! `'nonce-…'` source are allowed; under `'strict-dynamic'`, script requests
//! are allowed without a source-list match unless the element is
//! parser-inserted and unnonced, which callers check with
//! [`allows_parser_inserted_script`] before fetching. A parser-inserted
//! external script authorized only by its nonce, under a policy without
//! `'strict-dynamic'`, is still checked against the source list because the
//! page loader does not attach element nonces to those requests.
//! `base-uri` is enforced on parser-inserted `<base href>` elements only.
//! `'unsafe-eval'` is required for string compilation under a script policy.
//! Unsupported source expressions match nothing. Unsupported enforcement
//! directives deny protected loads and inline execution. Reporting endpoint
//! discovery supports `report-uri` and `report-to`, but report delivery is not
//! yet implemented. Report-only headers never grant access. This subset deliberately
//! blocks some valid CSP programs rather than silently granting capabilities.

use net::{DocumentPolicy, Headers, Request, RequestDestination, RequestError, ResponseInfo, Url};

/// Captures enforced CSP headers from the final document response.
///
/// Combined header values are CSP policy lists, whose members intersect. Local
/// file documents additionally deny external network access regardless of CSP.
#[must_use]
pub fn policy_from_headers(document_url: &Url, headers: &Headers) -> DocumentPolicy {
    DocumentPolicy {
        document_url: document_url.clone(),
        content_security_policies: headers
            .get("content-security-policy")
            .map(|value| {
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        block_external_network: document_url.scheme() == "file",
        reporting_endpoints: reporting_endpoints(document_url, headers),
    }
}

fn reporting_endpoints(document_url: &Url, headers: &Headers) -> Vec<(String, Url)> {
    let Some(value) = headers.get("reporting-endpoints") else {
        return Vec::new();
    };
    value
        .split(',')
        .filter_map(|member| {
            let (group, value) = member.trim().split_once('=')?;
            let url = value.trim().trim_matches('"');
            let resolved = document_url.join(url).ok()?;
            matches!(resolved.scheme(), "http" | "https")
                .then_some((group.trim().to_owned(), resolved))
        })
        .collect()
}

fn directive<'a>(policy: &'a str, name: &str) -> Option<Vec<&'a str>> {
    policy.split(';').find_map(|part| {
        let mut words = part.split_ascii_whitespace();
        words
            .next()
            .filter(|word| word.eq_ignore_ascii_case(name))?;
        Some(words.collect())
    })
}

fn supported(policy: &str) -> bool {
    policy
        .split(';')
        .filter_map(|part| part.split_ascii_whitespace().next())
        .all(|name| {
            matches!(
                name.to_ascii_lowercase().as_str(),
                "default-src"
                    | "script-src"
                    | "script-src-elem"
                    | "script-src-attr"
                    | "style-src"
                    | "style-src-elem"
                    | "style-src-attr"
                    | "img-src"
                    | "font-src"
                    | "connect-src"
                    | "media-src"
                    | "worker-src"
                    | "child-src"
                    | "frame-src"
                    | "object-src"
                    | "base-uri"
                    | "form-action"
                    | "frame-ancestors"
                    | "manifest-src"
                    | "sandbox"
                    | "navigate-to"
                    | "trusted-types"
                    | "require-trusted-types-for"
                    | "require-sri-for"
                    | "prefetch-src"
                    | "plugin-types"
                    | "reflected-xss"
                    | "disown-opener"
                    | "upgrade-insecure-requests"
                    | "block-all-mixed-content"
                    | "report-uri"
                    | "report-to"
            )
        })
}

fn sources(policy: &str, destination: RequestDestination, attributes: bool) -> Option<Vec<&str>> {
    let names: &[&str] = match destination {
        RequestDestination::Script if attributes => {
            &["script-src-attr", "script-src", "default-src"]
        }
        RequestDestination::Script => &["script-src-elem", "script-src", "default-src"],
        RequestDestination::Style if attributes => &["style-src-attr", "style-src", "default-src"],
        RequestDestination::Style => &["style-src-elem", "style-src", "default-src"],
        RequestDestination::Image => &["img-src", "default-src"],
        RequestDestination::Font => &["font-src", "default-src"],
        RequestDestination::Worker => &["worker-src", "child-src", "script-src", "default-src"],
        RequestDestination::Audio | RequestDestination::Video => &["media-src", "default-src"],
        RequestDestination::Document => &["frame-src", "child-src", "default-src"],
        _ => &["connect-src", "default-src"],
    };
    names.iter().find_map(|name| directive(policy, name))
}

fn authenticated_source(tokens: &[&str]) -> bool {
    tokens.iter().any(|token| {
        let token = token.to_ascii_lowercase();
        token.starts_with("'nonce-") || token.starts_with("'sha") || token == "'strict-dynamic'"
    })
}

/// Returns whether `target` may become the document's base URL under every
/// enforced `base-uri` directive in `policy`.
///
/// Callers must invoke this before accepting a `<base href>` value. The policy
/// is evaluated against the document URL, so `'self'` means the document's
/// origin. An absent `base-uri` directive permits the target.
#[must_use]
pub fn allows_base_url(policy: &DocumentPolicy, target: &Url) -> bool {
    allows_directive_target(policy, "base-uri", target)
}

/// Returns whether a form submission to `target` is permitted by every
/// enforced `form-action` directive in `policy`.
///
/// This checks only the CSP decision; form method, navigation, and submission
/// ownership remain with the caller. An absent `form-action` directive permits
/// the target.
#[must_use]
pub fn allows_form_action(policy: &DocumentPolicy, target: &Url) -> bool {
    sandbox_allows(policy, "allow-forms") && allows_directive_target(policy, "form-action", target)
}

/// Returns whether `ancestor` may embed the document protected by `policy`.
///
/// The current shell does not yet load nested browsing contexts; callers that
/// add iframe or frame loading must apply this check before exposing the
/// protected document. An absent `frame-ancestors` directive permits the
/// ancestor.
#[must_use]
pub fn allows_frame_ancestor(policy: &DocumentPolicy, ancestor: &Url) -> bool {
    allows_directive_target(policy, "frame-ancestors", ancestor)
}

/// Returns whether the web-app manifest request to `target` is permitted.
///
/// The current loader does not fetch manifest resources; callers that add
/// manifest loading must invoke this before the request. `manifest-src` falls
/// back to `default-src` when absent, as required by CSP.
#[must_use]
pub fn allows_manifest(policy: &DocumentPolicy, target: &Url) -> bool {
    policy.content_security_policies.iter().all(|value| {
        directive(value, "manifest-src")
            .or_else(|| directive(value, "default-src"))
            .is_none_or(|tokens| {
                tokens
                    .iter()
                    .any(|source| matches_source(source, &policy.document_url, target))
            })
    })
}

/// Returns whether a script-initiated top-level navigation to `target` is
/// permitted by every enforced CSP policy.
///
/// `navigate-to` does not fall back to `default-src`. A CSP `sandbox` policy
/// also requires `allow-top-navigation`; this browser has only a top-level
/// browsing context and cannot distinguish user-activated navigation.
#[must_use]
pub fn allows_navigation(policy: &DocumentPolicy, target: &Url) -> bool {
    sandbox_allows(policy, "allow-top-navigation")
        && allows_directive_target(policy, "navigate-to", target)
}

/// Returns whether CSP requires Trusted Types for script sinks.
///
/// This browser has not implemented Trusted Types objects or DOM sink typing.
/// When this returns `true`, it conservatively suppresses all page-script
/// execution rather than allowing string assignment to protected sinks.
#[must_use]
pub fn requires_trusted_types_for_script(policy: &DocumentPolicy) -> bool {
    policy.content_security_policies.iter().any(|value| {
        directive(value, "require-trusted-types-for").is_some_and(|tokens| {
            tokens
                .iter()
                .any(|token| token.eq_ignore_ascii_case("'script'"))
        })
    })
}

/// Returns whether every external resource with `destination` must carry
/// Subresource Integrity metadata.
///
/// The supported `require-sri-for` subset recognizes the `script` and `style`
/// tokens. Other tokens are ignored because this browser does not load the
/// resource classes covered by the historical directive.
#[must_use]
pub fn requires_subresource_integrity(
    policy: &DocumentPolicy,
    destination: RequestDestination,
) -> bool {
    let required = match destination {
        RequestDestination::Script => "script",
        RequestDestination::Style => "style",
        _ => return false,
    };
    policy.content_security_policies.iter().any(|value| {
        directive(value, "require-sri-for").is_some_and(|tokens| {
            tokens
                .iter()
                .any(|token| token.eq_ignore_ascii_case(required))
        })
    })
}

/// Returns the configured CSP report endpoints for every enforced policy.
///
/// `report-uri` URLs are resolved relative to the document. `report-to` group
/// names resolve through the response's `Reporting-Endpoints` header. The
/// returned endpoints are deduplicated in policy order. The browser currently
/// exposes this routing data for callers but does not transmit violation
/// reports.
#[must_use]
pub fn report_endpoints(policy: &DocumentPolicy) -> Vec<Url> {
    let mut endpoints = Vec::new();
    for value in &policy.content_security_policies {
        if let Some(tokens) = directive(value, "report-uri") {
            for token in tokens {
                let Ok(endpoint) = policy.document_url.join(token) else {
                    continue;
                };
                if matches!(endpoint.scheme(), "http" | "https") && !endpoints.contains(&endpoint) {
                    endpoints.push(endpoint);
                }
            }
        }
        if let Some(groups) = directive(value, "report-to") {
            for group in groups {
                for (name, endpoint) in &policy.reporting_endpoints {
                    if name == group && !endpoints.contains(endpoint) {
                        endpoints.push(endpoint.clone());
                    }
                }
            }
        }
    }
    endpoints
}

fn allows_directive_target(policy: &DocumentPolicy, name: &str, target: &Url) -> bool {
    policy.content_security_policies.iter().all(|value| {
        directive(value, name).is_none_or(|tokens| {
            tokens
                .iter()
                .any(|source| matches_source(source, &policy.document_url, target))
        })
    })
}

fn sandbox_allows(policy: &DocumentPolicy, capability: &str) -> bool {
    policy.content_security_policies.iter().all(|value| {
        directive(value, "sandbox").is_none_or(|tokens| {
            tokens
                .iter()
                .any(|token| token.eq_ignore_ascii_case(capability))
        })
    })
}

fn allows_script_execution(policy: &DocumentPolicy) -> bool {
    sandbox_allows(policy, "allow-scripts") && !requires_trusted_types_for_script(policy)
}

/// Whether an inline script or style element without a nonce may execute
/// under every policy.
///
/// Hash verification is unsupported and therefore never grants access. Use
/// [`allows_inline_script`] for a `<script>` element that may carry a nonce.
#[must_use]
pub fn allows_inline(policy: &DocumentPolicy, destination: RequestDestination) -> bool {
    if destination == RequestDestination::Script && !allows_script_execution(policy) {
        return false;
    }
    allows_inline_kind(policy, destination, false)
}

/// Whether an inline `<script>` whose `nonce` attribute is `nonce` may run
/// under every policy.
///
/// A policy allows it when its script source list holds `'nonce-<nonce>'`,
/// or when the list allows `'unsafe-inline'` and holds no nonce, hash, or
/// `'strict-dynamic'` source (which disable `'unsafe-inline'`). An empty or
/// absent nonce never matches. Local file documents, sandboxed documents
/// without `allow-scripts`, and documents requiring Trusted Types never run
/// scripts.
#[must_use]
pub fn allows_inline_script(policy: &DocumentPolicy, nonce: Option<&str>) -> bool {
    if policy.document_url.scheme() == "file" || !allows_script_execution(policy) {
        return false;
    }
    policy.content_security_policies.iter().all(|value| {
        supported(value)
            && sources(value, RequestDestination::Script, false).is_none_or(|tokens| {
                nonce_matches(&tokens, nonce)
                    || (!authenticated_source(&tokens)
                        && tokens
                            .iter()
                            .any(|token| token.eq_ignore_ascii_case("'unsafe-inline'")))
            })
    })
}

/// Whether a parser-inserted external `<script>` whose `nonce` attribute is
/// `nonce` passes the `'strict-dynamic'` rule of every policy: such a policy
/// blocks parser-inserted scripts unless their nonce matches.
///
/// This complements [`check_request`], which cannot tell parser-inserted
/// requests apart; the URL itself is still checked when it is requested.
#[must_use]
pub fn allows_parser_inserted_script(policy: &DocumentPolicy, nonce: Option<&str>) -> bool {
    policy.content_security_policies.iter().all(|value| {
        sources(value, RequestDestination::Script, false)
            .is_none_or(|tokens| !strict_dynamic(&tokens) || nonce_matches(&tokens, nonce))
    })
}

/// Whether any policy has a `base-uri` directive, so `<base href>` must be
/// checked with [`allows_base_url`].
#[must_use]
pub fn restricts_base_url(policy: &DocumentPolicy) -> bool {
    policy
        .content_security_policies
        .iter()
        .any(|value| directive(value, "base-uri").is_some())
}

/// Whether `tokens` hold a `'nonce-…'` source equal to `nonce`. Nonce
/// values compare case-sensitively; the `nonce-` keyword does not.
fn nonce_matches(tokens: &[&str], nonce: Option<&str>) -> bool {
    let Some(nonce) = nonce.filter(|nonce| !nonce.is_empty()) else {
        return false;
    };
    tokens.iter().any(|token| {
        token
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("'nonce-"))
            && token
                .strip_suffix('\'')
                .and_then(|token| token.get(7..))
                .is_some_and(|value| value == nonce)
    })
}

fn strict_dynamic(tokens: &[&str]) -> bool {
    tokens
        .iter()
        .any(|token| token.eq_ignore_ascii_case("'strict-dynamic'"))
}

/// Whether an inline event handler or style attribute may execute.
///
/// Uses the attribute-specific directive before the normal directive fallback.
#[must_use]
pub fn allows_inline_attribute(policy: &DocumentPolicy, destination: RequestDestination) -> bool {
    allows_inline_kind(policy, destination, true)
}

fn allows_inline_kind(
    policy: &DocumentPolicy,
    destination: RequestDestination,
    attribute: bool,
) -> bool {
    if destination == RequestDestination::Script && policy.document_url.scheme() == "file" {
        return false;
    }
    policy.content_security_policies.iter().all(|value| {
        supported(value)
            && sources(value, destination, attribute).is_none_or(|tokens| {
                !authenticated_source(&tokens)
                    && tokens
                        .iter()
                        .any(|token| token.eq_ignore_ascii_case("'unsafe-inline'"))
            })
    })
}

/// Whether string-to-code evaluation is explicitly allowed by every script policy.
///
/// Callers must gate `eval` and the `Function` constructor with this decision.
#[must_use]
pub fn allows_eval(policy: &DocumentPolicy) -> bool {
    if policy.document_url.scheme() == "file" || !allows_script_execution(policy) {
        return false;
    }
    policy.content_security_policies.iter().all(|value| {
        supported(value)
            && directive(value, "script-src")
                .or_else(|| directive(value, "default-src"))
                .is_none_or(|tokens| {
                    tokens
                        .iter()
                        .any(|token| token.eq_ignore_ascii_case("'unsafe-eval'"))
                })
    })
}

fn matches_source(source: &str, document: &Url, target: &Url) -> bool {
    // CSP source grammar is stricter than WHATWG URL parsing: do not let URL
    // normalization reinterpret malformed bytes as an allowed source.
    if source.contains('\\') || source.chars().any(|ch| ch.is_ascii_control()) {
        return false;
    }
    match source.to_ascii_lowercase().as_str() {
        "'self'" => {
            return document.origin() == target.origin()
                && document.origin().ascii_serialization() != "null";
        }
        "*" => return matches!(target.scheme(), "http" | "https"),
        _ if source.starts_with('\'') => return false,
        _ => {}
    }
    if source.ends_with(':') && !source.contains('/') {
        return target
            .scheme()
            .eq_ignore_ascii_case(source.trim_end_matches(':'));
    }
    let expanded = if source.contains("://") {
        source.to_owned()
    } else {
        format!("{}://{source}", document.scheme())
    };
    // Interpret wildcards only inside the authority. Rewriting across the
    // whole expression could mistake path bytes for an authority wildcard.
    let Some((scheme, remainder)) = expanded.split_once("://") else {
        return false;
    };
    let (authority, path) = remainder.split_once('/').unwrap_or((remainder, ""));
    let wildcard = authority.starts_with("*.");
    let authority = authority.strip_prefix("*.").unwrap_or(authority);
    let wildcard_port = authority.ends_with(":*");
    let authority = authority.strip_suffix(":*").unwrap_or(authority);
    if authority.contains('*')
        || path.contains('*')
        || authority.contains('@')
        || authority.contains('%')
    {
        return false;
    }
    let parseable = format!("{scheme}://{authority}/{path}");
    let Ok(allowed) = Url::parse(&parseable) else {
        return false;
    };
    if !matches!(allowed.scheme(), "http" | "https")
        || !allowed.username().is_empty()
        || allowed.password().is_some()
        || allowed.query().is_some()
        || allowed.fragment().is_some()
    {
        return false;
    }
    let (Some(host), Some(expected)) = (target.host_str(), allowed.host_str()) else {
        return false;
    };
    let host_matches = if wildcard {
        host.ends_with(&format!(".{expected}"))
    } else {
        host == expected
    };
    let path_matches = if allowed.path().ends_with('/') {
        target.path().starts_with(allowed.path())
    } else {
        target.path() == allowed.path()
    };
    host_matches
        && target.scheme() == allowed.scheme()
        && (wildcard_port || target.port_or_known_default() == allowed.port_or_known_default())
        && path_matches
}

fn denied() -> RequestError {
    RequestError::UnsupportedFeature("document security policy")
}

/// Checks document policy before cookies, caches, preflight or transport.
///
/// Redirect hops retain their original document policy. HTTP from local-file
/// contexts is denied even when legacy callers omit explicit policy metadata.
pub fn check_request(request: &Request) -> Result<(), RequestError> {
    let target = Url::parse(request.active_url()).map_err(|_| denied())?;
    let environment = request.environment();
    let policy = environment.document_policy.as_ref();
    let target = policy.map_or(target.clone(), |policy| policy.upgrade_url(target));
    let origin_url = environment
        .origin
        .as_ref()
        .and_then(|origin| Url::parse(&origin.as_str()).ok());
    let document = policy
        .map(|policy| &policy.document_url)
        .or(origin_url.as_ref())
        .or(environment.base_url.as_ref());
    if matches!(target.scheme(), "http" | "https")
        && environment
            .base_url
            .as_ref()
            .is_some_and(|base| base.scheme() == "file")
    {
        return Err(denied());
    }
    if let Some(document) = document {
        if matches!(target.scheme(), "http" | "https")
            && (document.scheme() == "file"
                || policy.is_some_and(|policy| policy.block_external_network))
        {
            return Err(denied());
        }
        if document.scheme() == "https"
            && target.scheme() == "http"
            && request.destination() != RequestDestination::Document
            && (policy.is_some()
                || matches!(
                    request.destination(),
                    RequestDestination::Script
                        | RequestDestination::Style
                        | RequestDestination::Worker
                ))
        {
            return Err(denied());
        }
    }
    if let Some(policy) = policy {
        for value in &policy.content_security_policies {
            if !supported(value) {
                return Err(denied());
            }
        }
        if request.is_document_navigation() {
            return allows_navigation(policy, &target)
                .then_some(())
                .ok_or_else(denied);
        }
        if request.destination() == RequestDestination::Script && !allows_script_execution(policy) {
            return Err(denied());
        }
        for value in &policy.content_security_policies {
            if let Some(tokens) = sources(value, request.destination(), false) {
                // CSP3 script-src pre-request check: a matching nonce allows
                // the request, and under 'strict-dynamic' host sources are
                // ignored and script requests are allowed (callers check
                // parser-inserted elements with
                // `allows_parser_inserted_script`).
                if request.destination() == RequestDestination::Script
                    && (nonce_matches(&tokens, request.cryptographic_nonce())
                        || strict_dynamic(&tokens))
                {
                    continue;
                }
                if !tokens
                    .iter()
                    .any(|source| matches_source(source, &policy.document_url, &target))
                {
                    return Err(denied());
                }
            }
        }
    }
    Ok(())
}

fn javascript_mime(mime: &str) -> bool {
    matches!(
        mime,
        "text/javascript"
            | "application/javascript"
            | "application/ecmascript"
            | "text/ecmascript"
            | "application/x-javascript"
            | "text/javascript1.0"
            | "text/javascript1.1"
            | "text/javascript1.2"
            | "text/javascript1.3"
            | "text/javascript1.4"
            | "text/javascript1.5"
            | "text/jscript"
            | "text/livescript"
            | "text/x-ecmascript"
            | "text/x-javascript"
            | "application/x-ecmascript"
    )
}

/// Checks CORP and script/style MIME restrictions before any body is exposed.
///
/// CORP is conservatively honored for trusted loader paths as well as no-CORS
/// requests. Top-level document navigation is exempt. Invalid CORP values deny
/// cross-origin responses. This does not implement body sniffing or COEP.
pub fn check_response(request: &Request, info: &ResponseInfo) -> Result<(), RequestError> {
    let target = Url::parse(&info.url).map_err(|_| denied())?;
    let environment = request.environment();
    let origin_url = environment
        .origin
        .as_ref()
        .and_then(|origin| Url::parse(&origin.as_str()).ok());
    let client = environment
        .document_policy
        .as_ref()
        .map(|policy| &policy.document_url)
        .or(origin_url.as_ref())
        .or(environment.base_url.as_ref());
    if !request.is_document_navigation()
        && let Some(corp) = info.headers.get("cross-origin-resource-policy")
    {
        let same_origin = client.is_some_and(|client| {
            client.origin() == target.origin() && client.origin().ascii_serialization() != "null"
        });
        let permitted = match corp.trim() {
            "cross-origin" => true,
            "same-origin" => same_origin,
            "same-site" => {
                client.is_some_and(|client| security::cookies::same_site(client, &target))
                    && !(client.is_some_and(|client| client.scheme() == "http")
                        && target.scheme() == "https")
            }
            _ => same_origin,
        };
        if !permitted {
            return Err(denied());
        }
    }
    let mime = info
        .headers
        .get("content-type")
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let nosniff = info
        .headers
        .get("x-content-type-options")
        .is_some_and(|value| {
            value
                .split(',')
                .next()
                .is_some_and(|value| value.trim().eq_ignore_ascii_case("nosniff"))
        });
    match request.destination() {
        RequestDestination::Script | RequestDestination::Worker => {
            if mime.starts_with("audio/")
                || mime.starts_with("video/")
                || mime.starts_with("image/")
                || mime == "text/csv"
                || (nosniff && !javascript_mime(&mime))
            {
                return Err(denied());
            }
        }
        RequestDestination::Style if nosniff && mime != "text/css" => return Err(denied()),
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use net::{FetchEnvironment, RequestMode, ResponseType};

    fn policy(value: &str) -> DocumentPolicy {
        let mut headers = Headers::new();
        headers
            .append_str("content-security-policy", value)
            .unwrap();
        policy_from_headers(
            &Url::parse("https://app.test/index.html").unwrap(),
            &headers,
        )
    }

    fn request(url: &str, destination: RequestDestination, policy: DocumentPolicy) -> Request {
        let mut request = Request::get(url);
        let mut environment = FetchEnvironment::from_url(policy.document_url.clone()).unwrap();
        environment.document_policy = Some(policy);
        request.set_environment(environment);
        request.set_destination(destination);
        request
    }

    fn response(url: &str, fields: &[(&str, &str)]) -> ResponseInfo {
        let mut headers = Headers::new();
        for (name, value) in fields {
            headers.append_str(name, value).unwrap();
        }
        ResponseInfo {
            status: 200,
            status_text: "OK".into(),
            url: url.into(),
            headers,
            response_origin: None,
            request_origin: None,
            request_mode: RequestMode::Cors,
            response_type: ResponseType::Basic,
            redirect_count: 0,
            from_cache: false,
        }
    }

    #[test]
    fn csp_headers_intersect_and_apply_directive_fallbacks() {
        let policy = policy(
            "default-src 'none'; script-src 'self' https://cdn.test/assets/, script-src https://cdn.test/assets/",
        );
        assert!(
            check_request(&request(
                "https://cdn.test/assets/a.js",
                RequestDestination::Script,
                policy.clone()
            ))
            .is_ok()
        );
        for url in [
            "https://app.test/a.js",
            "https://cdn.test/outside/a.js",
            "https://cdn.test.evil/assets/a.js",
        ] {
            assert!(
                check_request(&request(url, RequestDestination::Script, policy.clone())).is_err()
            );
        }
        assert!(
            check_request(&request(
                "https://cdn.test/assets/a.js",
                RequestDestination::Empty,
                policy
            ))
            .is_err()
        );
    }

    #[test]
    fn inline_authentication_and_unsupported_directives_fail_closed() {
        assert!(allows_inline(
            &policy("script-src 'unsafe-inline'"),
            RequestDestination::Script
        ));
        assert!(!allows_inline(
            &policy("script-src 'unsafe-inline' 'nonce-abc'"),
            RequestDestination::Script
        ));
        assert!(!allows_inline(
            &policy("script-src 'unsafe-inline' 'sha256-abc'"),
            RequestDestination::Script
        ));
        assert!(!allows_inline(
            &policy("script-src 'unsafe-inline'; sandbox"),
            RequestDestination::Script
        ));
        assert!(
            check_request(&request(
                "https://app.test/a.js",
                RequestDestination::Script,
                policy("script-src 'self' 'strict-dynamic'")
            ))
            .is_ok()
        );
        assert!(!allows_parser_inserted_script(
            &policy("script-src 'self' 'strict-dynamic'"),
            None
        ));
        assert!(!allows_inline(
            &policy("script-src 'unsafe-inline' 'NONCE-abc'"),
            RequestDestination::Script
        ));
        assert!(
            check_request(&request(
                "https://app.test/a.js",
                RequestDestination::Script,
                policy("script-src 'self' 'STRICT-DYNAMIC'")
            ))
            .is_ok()
        );
        assert!(!allows_parser_inserted_script(
            &policy("script-src 'self' 'STRICT-DYNAMIC'"),
            None
        ));
        assert!(!allows_eval(&policy("script-src 'self'")));
        assert!(allows_eval(&policy("script-src 'unsafe-eval'")));
        assert!(!allows_inline_attribute(
            &policy("script-src 'unsafe-inline'; script-src-attr 'none'"),
            RequestDestination::Script
        ));
    }

    #[test]
    fn nonces_authorize_inline_and_external_scripts() {
        let csp = policy("script-src 'nonce-abc' 'unsafe-inline'");
        assert!(allows_inline_script(&csp, Some("abc")));
        assert!(!allows_inline_script(&csp, Some("ABC")));
        assert!(!allows_inline_script(&csp, Some("")));
        assert!(!allows_inline_script(&csp, None));
        // The keyword is case-insensitive; the value is not.
        assert!(allows_inline_script(
            &policy("script-src 'NONCE-abc'"),
            Some("abc")
        ));
        // Without nonce sources, 'unsafe-inline' still applies.
        assert!(allows_inline_script(
            &policy("script-src 'unsafe-inline'"),
            None
        ));
        // Every policy must allow it.
        assert!(!allows_inline_script(
            &policy("script-src 'nonce-abc', script-src 'nonce-other'"),
            Some("abc")
        ));
        let mut nonced = request(
            "https://cdn.other/a.js",
            RequestDestination::Script,
            policy("script-src 'nonce-abc'"),
        );
        assert!(check_request(&nonced).is_err());
        nonced.set_cryptographic_nonce(Some("abc".into()));
        assert!(check_request(&nonced).is_ok());
        assert!(allows_parser_inserted_script(
            &policy("script-src 'nonce-abc' 'strict-dynamic'"),
            Some("abc")
        ));
        assert!(allows_parser_inserted_script(
            &policy("script-src 'self'"),
            None
        ));
        // 'strict-dynamic' does not loosen non-script destinations.
        assert!(
            check_request(&request(
                "https://cdn.other/a.css",
                RequestDestination::Style,
                policy("default-src 'self' 'strict-dynamic'")
            ))
            .is_err()
        );
    }

    #[test]
    fn base_uri_is_supported_and_matches_sources() {
        let csp = policy("base-uri 'self'; script-src 'unsafe-inline'");
        assert!(allows_inline_script(&csp, None));
        assert!(restricts_base_url(&csp));
        assert!(allows_base_url(
            &csp,
            &Url::parse("https://app.test/docs/").unwrap()
        ));
        assert!(!allows_base_url(
            &csp,
            &Url::parse("https://evil.test/").unwrap()
        ));
        assert!(!restricts_base_url(&policy("script-src 'self'")));
    }

    #[test]
    fn sandbox_restricts_scripts_forms_and_top_level_navigation() {
        let target = Url::parse("https://app.test/next").unwrap();
        let restricted = policy("sandbox; script-src 'unsafe-inline'; form-action 'self'");
        assert!(!allows_inline(&restricted, RequestDestination::Script));
        assert!(!allows_eval(&restricted));
        assert!(!allows_form_action(&restricted, &target));
        assert!(!allows_navigation(&restricted, &target));
        assert!(
            check_request(&request(
                "https://app.test/main.js",
                RequestDestination::Script,
                restricted
            ))
            .is_err()
        );

        let permitted = policy(
            "sandbox allow-scripts allow-forms allow-top-navigation; script-src 'unsafe-inline'; \
             form-action 'self'; navigate-to 'self'",
        );
        assert!(allows_inline(&permitted, RequestDestination::Script));
        assert!(allows_form_action(&permitted, &target));
        assert!(allows_navigation(&permitted, &target));
        assert!(!allows_navigation(
            &permitted,
            &Url::parse("https://other.test/next").unwrap()
        ));
    }

    #[test]
    fn trusted_types_requirement_disables_page_script_execution() {
        let required = policy(
            "require-trusted-types-for 'script'; trusted-types app-policy; script-src 'self' 'unsafe-inline'",
        );
        assert!(requires_trusted_types_for_script(&required));
        assert!(!allows_inline(&required, RequestDestination::Script));
        assert!(!allows_eval(&required));
        assert!(
            check_request(&request(
                "https://app.test/main.js",
                RequestDestination::Script,
                required
            ))
            .is_err()
        );

        assert!(
            check_request(&request(
                "https://app.test/logo.png",
                RequestDestination::Image,
                policy("trusted-types app-policy; img-src 'self'")
            ))
            .is_ok()
        );
    }

    #[test]
    fn require_sri_for_selects_only_scripts_and_styles() {
        let policy = policy("require-sri-for script style");
        assert!(requires_subresource_integrity(
            &policy,
            RequestDestination::Script
        ));
        assert!(requires_subresource_integrity(
            &policy,
            RequestDestination::Style
        ));
        assert!(!requires_subresource_integrity(
            &policy,
            RequestDestination::Image
        ));
    }

    #[test]
    fn report_endpoints_resolve_report_uri_and_report_to_groups() {
        let mut headers = Headers::new();
        headers
            .append_str(
                "content-security-policy",
                "report-uri /csp; report-to csp-group",
            )
            .unwrap();
        headers
            .append_str(
                "reporting-endpoints",
                "csp-group=\"https://reports.test/csp\", ignored=\"file:///tmp/report\"",
            )
            .unwrap();
        let policy = policy_from_headers(&Url::parse("https://app.test/page").unwrap(), &headers);
        assert_eq!(
            report_endpoints(&policy),
            [
                Url::parse("https://app.test/csp").unwrap(),
                Url::parse("https://reports.test/csp").unwrap(),
            ]
        );
    }

    #[test]
    fn legacy_and_unimplemented_resource_directives_do_not_reject_the_policy() {
        let policy = policy(
            "plugin-types application/x-example; reflected-xss block; disown-opener; prefetch-src 'none'; img-src 'self'",
        );
        assert!(
            check_request(&request(
                "https://app.test/logo.png",
                RequestDestination::Image,
                policy
            ))
            .is_ok()
        );
    }

    #[test]
    fn host_wildcards_respect_label_and_port_boundaries() {
        let document = Url::parse("https://app.test/").unwrap();
        let allowed =
            |source, target| matches_source(source, &document, &Url::parse(target).unwrap());
        assert!(allowed(
            "https://*.cdn.test:*",
            "https://one.cdn.test:8443/a"
        ));
        assert!(!allowed("https://*.cdn.test", "https://cdn.test/a"));
        assert!(!allowed("https://*.cdn.test", "https://evilcdn.test/a"));
        assert!(!allowed("https://cdn.test", "https://cdn.test:8443/a"));
        assert!(!allowed("https://user@cdn.test", "https://cdn.test/a"));
        assert!(!allowed(
            r"https://cdn.test/path\segment/",
            "https://cdn.test/path/segment/a"
        ));
        assert!(!allowed("https://%63dn.test/", "https://cdn.test/a"));
        assert!(!allowed("https://cdn.test/\u{0000}", "https://cdn.test/"));
        assert!(!allowed(
            "https://cdn.test/path://*.foo",
            "https://evil.cdn.test/path://foo"
        ));
        assert!(!allowed(
            "https://cdn.test:*/path*",
            "https://cdn.test:8443/path"
        ));
        assert!(!allowed(
            "https://cdn.test/path://*.foo",
            "https://cdn.test/path://*.foo"
        ));
    }

    #[test]
    fn mixed_content_and_legacy_file_contexts_deny_before_network() {
        assert!(
            check_request(&request(
                "http://app.test/a.js",
                RequestDestination::Script,
                policy("")
            ))
            .is_err()
        );
        let mut request = Request::get("https://remote.test/a");
        request.set_environment(FetchEnvironment {
            base_url: Some(Url::parse("file:///tmp/page.html").unwrap()),
            ..FetchEnvironment::default()
        });
        assert!(check_request(&request).is_err());
    }

    #[test]
    fn additional_csp_directives_are_supported_and_enforced_at_their_boundaries() {
        let policy = policy(
            "base-uri 'self'; form-action https://forms.test; frame-ancestors https://embed.test; \
             manifest-src https://assets.test; script-src https://cdn.test; default-src 'none'",
        );
        assert!(allows_base_url(
            &policy,
            &Url::parse("https://app.test/static/").unwrap()
        ));
        assert!(!allows_base_url(
            &policy,
            &Url::parse("https://other.test/static/").unwrap()
        ));
        assert!(allows_form_action(
            &policy,
            &Url::parse("https://forms.test/submit").unwrap()
        ));
        assert!(!allows_form_action(
            &policy,
            &Url::parse("https://app.test/submit").unwrap()
        ));
        assert!(allows_frame_ancestor(
            &policy,
            &Url::parse("https://embed.test/frame").unwrap()
        ));
        assert!(!allows_frame_ancestor(
            &policy,
            &Url::parse("https://other.test/frame").unwrap()
        ));
        assert!(allows_manifest(
            &policy,
            &Url::parse("https://assets.test/site.webmanifest").unwrap()
        ));
        assert!(!allows_manifest(
            &policy,
            &Url::parse("https://app.test/site.webmanifest").unwrap()
        ));

        let request = request(
            "https://cdn.test/script.js",
            RequestDestination::Script,
            policy,
        );
        assert!(check_request(&request).is_ok());
    }

    #[test]
    fn corp_restricts_trusted_loader_paths_and_uses_document_origin() {
        let request = request("https://cdn.test/a", RequestDestination::Image, policy(""));
        assert!(
            check_response(
                &request,
                &response(
                    "https://cdn.test/a",
                    &[("cross-origin-resource-policy", "same-origin")]
                )
            )
            .is_err()
        );
        assert!(
            check_response(
                &request,
                &response(
                    "https://cdn.test/a",
                    &[("cross-origin-resource-policy", "cross-origin")]
                )
            )
            .is_ok()
        );
        assert!(
            check_response(
                &request,
                &response(
                    "https://app.test/a",
                    &[("cross-origin-resource-policy", "same-origin")]
                )
            )
            .is_ok()
        );
    }

    #[test]
    fn nosniff_blocks_wrong_and_missing_script_or_stylesheet_mime() {
        for (destination, valid) in [
            (RequestDestination::Script, "text/javascript"),
            (RequestDestination::Style, "text/css"),
        ] {
            let request = request("https://app.test/resource", destination, policy(""));
            for mime in ["text/html", "application/json", ""] {
                assert!(
                    check_response(
                        &request,
                        &response(
                            "https://app.test/resource",
                            &[
                                ("x-content-type-options", "nosniff"),
                                ("content-type", mime)
                            ]
                        )
                    )
                    .is_err()
                );
            }
            assert!(
                check_response(
                    &request,
                    &response(
                        "https://app.test/resource",
                        &[
                            ("x-content-type-options", "nosniff"),
                            ("content-type", valid)
                        ]
                    )
                )
                .is_ok()
            );
        }
        let request = request("https://app.test/a", RequestDestination::Script, policy(""));
        assert!(
            check_response(
                &request,
                &response("https://app.test/a", &[("content-type", "image/png")])
            )
            .is_err()
        );
    }

    #[test]
    fn insecure_upgrade_is_checked_against_the_effective_secure_target() {
        let request = request(
            "http://app.test/a.js",
            RequestDestination::Script,
            policy("script-src 'self'; upgrade-insecure-requests"),
        );
        assert!(check_request(&request).is_ok());
        let metadata = request.environment().document_policy.as_ref().unwrap();
        assert_eq!(
            metadata
                .upgrade_url(Url::parse("http://app.test:80/a.js").unwrap())
                .as_str(),
            "https://app.test/a.js"
        );
        assert_eq!(
            metadata
                .upgrade_url(Url::parse("http://app.test:8080/a.js").unwrap())
                .as_str(),
            "https://app.test:8080/a.js"
        );
    }

    #[test]
    fn origin_only_legacy_context_still_blocks_mixed_content() {
        let mut request = Request::get("http://remote.test/a.js");
        request.set_destination(RequestDestination::Script);
        request.set_environment(FetchEnvironment {
            origin: Some(net::Origin::parse("https://app.test").unwrap()),
            ..FetchEnvironment::default()
        });
        assert!(check_request(&request).is_err());
    }
}
