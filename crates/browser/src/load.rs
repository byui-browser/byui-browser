//! Loading a page from an address: fetch the document, then the stylesheets
//! and scripts it references.

use std::{
    collections::HashSet,
    fmt,
    future::Future,
    io,
    pin::Pin,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

use devtools::performance::{EventCategory, TimelineEvent};

use futures_util::future::join_all;
use net::{
    NetworkEvent, NetworkObserver, NetworkPhase, Request, RequestController, RequestDestination,
    Url,
};
use security::{
    Origin, RendererSecurityContext, StoragePermission,
    permissions::{PermissionKind, PermissionPolicy, PermissionState},
};

use crate::{FontResource, ImageResource, Page, PageResources, attribute};

/// Why a page, or the main document of a page, could not be loaded.
///
/// Subresource failures never surface as a `LoadError`; the loader skips the
/// stylesheet or script and logs a warning instead.
#[derive(Debug)]
pub enum LoadError {
    /// The typed address is empty or is not a valid URL, even after the
    /// default `https://` scheme was added.
    InvalidUrl {
        /// The address as the user typed it, trimmed.
        address: String,
        /// Why the URL parser rejected it.
        reason: String,
    },
    /// The request failed before a response was delivered, or its body could
    /// not be read (DNS, connection, TLS, unsupported scheme, ...).
    Request(net::RequestError),
    /// The server answered, but not with a 2xx status.
    Status {
        /// The HTTP status code of the response.
        status: u16,
        /// The canonical reason phrase, possibly empty.
        status_text: String,
    },
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl { address, reason } => {
                write!(f, "\"{address}\" is not a valid address: {reason}")
            }
            Self::Request(error) => write!(f, "the request failed: {error}"),
            Self::Status {
                status,
                status_text,
            } => write!(f, "the server responded with status {status} {status_text}"),
        }
    }
}

impl std::error::Error for LoadError {}

impl From<net::RequestError> for LoadError {
    fn from(error: net::RequestError) -> Self {
        Self::Request(error)
    }
}

/// Turns text typed in the address bar into a URL.
///
/// Surrounding whitespace is trimmed. Input containing `://` is parsed as
/// written; anything else gets `https://` prepended. There is no search
/// fallback: text that is not a URL is an error.
pub fn normalize_address(input: &str) -> Result<Url, LoadError> {
    let address = input.trim();
    let candidate = if address.contains("://") {
        address.to_owned()
    } else {
        format!("https://{address}")
    };
    if address.is_empty() {
        return Err(LoadError::InvalidUrl {
            address: String::new(),
            reason: "the address is empty".into(),
        });
    }
    Url::parse(&candidate).map_err(|error| LoadError::InvalidUrl {
        address: address.to_owned(),
        reason: error.to_string(),
    })
}

/// A fetched resource body (text by default) and the URL it was finally
/// served from.
struct Fetched<B = String> {
    /// Final URL after redirects; the base for resolving relative links.
    url: Url,
    body: B,
    policy: Option<net::DocumentPolicy>,
    /// The `charset` the response's `Content-Type` declared, which decoded
    /// a text body; `None` for UTF-8 by default.
    encoding: Option<String>,
}

// Browser-owned loader metadata. Cross-origin passive/classic subresources
// retain the existing readable loader path but explicitly omit credentials:
// the current Fetch API cannot expose opaque bodies to this trusted loader.
fn resource_request(url: &Url, document_url: Option<&Url>, is_main: bool) -> Request {
    let mut request = Request::get(url.as_str());
    let client = document_url.unwrap_or(url);
    if let Ok(mut environment) = net::FetchEnvironment::from_url(client.clone()) {
        if is_main {
            environment.referrer = None;
            request.set_environment(environment);
            request
                .set_mode(net::RequestMode::Navigate)
                .expect("GET navigation");
            request.set_credentials_mode(net::CredentialsMode::Include);
            request.set_destination(net::RequestDestination::Document);
            request.set_initiator(net::InitiatorType::Document);
            if document_url.is_none() {
                // A direct browser-UI navigation (typed address, bookmark):
                // user-initiated, reported as `Sec-Fetch-Site: none` and
                // `Sec-Fetch-User: ?1` like Chrome.
                request.set_browser_initiated(true);
                request.set_user_activation(true);
            }
        } else if document_url.is_some() && client.origin() == url.origin() {
            request.set_environment(environment);
        } else {
            request.set_credentials_mode(net::CredentialsMode::Omit);
        }
    } else {
        request.set_credentials_mode(net::CredentialsMode::Omit);
    }
    request
}

fn attach_policy(
    request: &mut Request,
    document_url: Option<&Url>,
    policy: Option<net::DocumentPolicy>,
    destination: RequestDestination,
) {
    // Preserve client identity for cross-origin trusted-loader requests too.
    // Credentials remain omitted by resource_request on that path.
    if let Some(url) = document_url {
        let mut environment = net::FetchEnvironment::from_url(url.clone()).unwrap_or_else(|_| {
            net::FetchEnvironment {
                base_url: Some(url.clone()),
                ..net::FetchEnvironment::default()
            }
        });
        environment.document_policy = policy;
        if destination != RequestDestination::Font
            && !request.is_document_navigation()
            && Url::parse(request.url()).is_ok_and(|target| target.origin() != url.origin())
        {
            // Preserve this loader's credential-free readable classic/passive
            // path; browser policy still derives identity from document_policy.
            environment.origin = None;
        }
        request.set_environment(environment);
    }
}

/// Fetches `url` as text with the request `destination`, failing on a
/// non-2xx status.
///
/// `prepare`, when given, sees the request before it is sent, so a caller
/// can record its ID to match its network events (such as redirects) or add
/// element metadata such as a script nonce.
#[allow(clippy::too_many_arguments)]
async fn fetch_document(
    controller: &RequestController,
    url: Url,
    destination: RequestDestination,
    prepare: Option<&(dyn Fn(&mut Request) + Sync)>,
    document_url: Option<&Url>,
    is_main: bool,
    policy: Option<net::DocumentPolicy>,
    integrity: Option<String>,
) -> Result<Fetched, LoadError> {
    log::trace!("fetching {url}");
    let mut request = resource_request(&url, document_url, is_main);
    request.set_destination(destination);
    request.set_integrity(integrity);
    attach_policy(&mut request, document_url, policy, destination);
    if let Some(prepare) = prepare {
        prepare(&mut request);
    }
    let response = controller.fetch(request).await?;
    log::debug!("GET {url} -> {}", response.status);
    // Like other browsers, a navigation shows the page a server sends with
    // a client or server error status (such as a 404 page or a 429 "unusual
    // traffic" page); only an empty error body becomes a load error.
    let error_document =
        is_main && destination == RequestDestination::Document && response.status >= 400;
    let status_error = LoadError::Status {
        status: response.status,
        status_text: response.status_text.clone(),
    };
    if !(200..300).contains(&response.status) && !error_document {
        return Err(status_error);
    }
    // The response URL is empty for filtered responses; keep the request URL.
    let final_url = Url::parse(&response.url).unwrap_or(url);
    let policy = Some(crate::document_policy::policy_from_headers(
        &final_url,
        &response.headers,
    ));
    // Documents honor a BOM and `<meta charset>` as well as the
    // Content-Type charset (Google's basic page is windows-1252).
    let (body, encoding) = if destination == RequestDestination::Document {
        let content_type = response.headers.get("content-type");
        let bytes = response.body.bytes().await?;
        let encoding = net::html_encoding::document_encoding(&bytes, content_type.as_deref());
        (
            net::html_encoding::decode_document(&bytes, content_type.as_deref()),
            Some(encoding.name().to_owned()),
        )
    } else {
        let encoding = declared_charset(&response.headers);
        (response.body.text().await?, encoding)
    };
    log::debug!("fetched {final_url}: {} bytes", body.len());
    if error_document && body.trim().is_empty() {
        return Err(status_error);
    }
    Ok(Fetched {
        url: final_url,
        body,
        policy,
        encoding,
    })
}

/// Returns the `charset` parameter of a response's `Content-Type`, which
/// [`net::Body::text`]-style decoding honors.
fn declared_charset(headers: &net::Headers) -> Option<String> {
    let content_type = headers.get("content-type")?;
    content_type.split(';').skip(1).find_map(|parameter| {
        let (name, value) = parameter.trim().split_once('=')?;
        name.trim()
            .eq_ignore_ascii_case("charset")
            .then(|| value.trim().trim_matches('"').to_owned())
    })
}

/// Fetches the classic script at `url` for a script element that a page
/// script inserted into the document whose URL is `document_url`, applying
/// that document's `policy`. `nonce` is the element's `nonce`, which a
/// `'nonce-…'` source of the policy may authorize. Fails on a non-2xx status
/// or network error.
pub(crate) async fn fetch_script(
    controller: &RequestController,
    url: Url,
    document_url: &Url,
    policy: net::DocumentPolicy,
    nonce: Option<String>,
) -> Result<String, LoadError> {
    let attach_nonce = move |request: &mut Request| request.set_cryptographic_nonce(nonce.clone());
    fetch_document(
        controller,
        url,
        RequestDestination::Script,
        Some(&attach_nonce),
        Some(document_url),
        false,
        Some(policy),
        None,
    )
    .await
    .map(|fetched| fetched.body)
}

/// Fetches the style sheet at `url` for a `<link>` element of the document
/// at `document_url`, applying that document's `policy`, then its
/// `@import`s, relative to each sheet's URL.
///
/// Returns the sheet's final URL and its parts in cascade order (imports
/// first) with `url()`s made absolute, as the page loader does for
/// parser-inserted links. Fails on a non-2xx status or network error of the
/// sheet itself; a failed import is skipped.
pub(crate) async fn fetch_stylesheet(
    controller: &RequestController,
    url: Url,
    document_url: &Url,
    policy: net::DocumentPolicy,
) -> Result<(Url, Vec<String>), LoadError> {
    let fetch = |url: Url, destination: RequestDestination, integrity: Option<String>| {
        let policy = policy.clone();
        async move {
            fetch_document(
                controller,
                url,
                destination,
                None,
                Some(document_url),
                false,
                Some(policy),
                integrity,
            )
            .await
        }
    };
    let sheet = fetch(url, RequestDestination::Style, None).await?;
    let final_url = sheet.url.clone();
    let timeline = Mutex::new(Vec::new());
    let parts = expand_imports(&fetch, vec![(sheet.url, sheet.body, None)], &timeline)
        .await
        .into_iter()
        .map(|(base, source, _)| absolute_css_urls(&source, &base))
        .collect();
    Ok((final_url, parts))
}

/// Fetches the image at `url` for an `<img>` element of the document at
/// `document_url`, applying that document's `policy`. Fails on a non-2xx
/// status or network error.
pub(crate) async fn fetch_image(
    controller: &RequestController,
    url: Url,
    document_url: &Url,
    policy: net::DocumentPolicy,
) -> Result<Vec<u8>, LoadError> {
    fetch_bytes(
        controller,
        url,
        Some(document_url),
        RequestDestination::Image,
        Some(policy),
    )
    .await
    .map(|fetched| fetched.body)
}

/// Fetches `url` as raw bytes, failing on a non-2xx status.
async fn fetch_bytes(
    controller: &RequestController,
    url: Url,
    document_url: Option<&Url>,
    destination: RequestDestination,
    policy: Option<net::DocumentPolicy>,
) -> Result<Fetched<Vec<u8>>, LoadError> {
    log::trace!("fetching {url} as bytes");
    let mut request = resource_request(&url, document_url, false);
    request.set_destination(destination);
    attach_policy(&mut request, document_url, policy, destination);
    // Fonts use CORS even when cross-origin; passive/classic resources keep
    // the loader's current credential-free trusted path.
    if destination == RequestDestination::Font {
        request.set_mode(net::RequestMode::Cors)?;
        request.set_credentials_mode(net::CredentialsMode::SameOrigin);
    }
    let response = controller.fetch(request).await?;
    log::debug!("GET {url} -> {}", response.status);
    if !(200..300).contains(&response.status) {
        return Err(LoadError::Status {
            status: response.status,
            status_text: response.status_text,
        });
    }
    let final_url = Url::parse(&response.url).unwrap_or(url);
    let body = response.body.bytes().await?;
    Ok(Fetched {
        url: final_url,
        body,
        policy: None,
        encoding: None,
    })
}

/// Loads a direct browser-UI navigation at `address` through `controller`.
///
/// For page-initiated navigations, use [`PageLoader::load_with_redirects_from`]
/// so the browser can preserve the initiating site for SameSite cookie checks.
///
/// `address` is normalized with [`normalize_address`]. The main document must
/// load with a 2xx status or this returns a [`LoadError`]; callers show
/// [`error_page`] in that case.
///
/// The returned [`Page`] holds the document plus, in document order, every
/// `<link rel="stylesheet">` and `<style>` as [`Page::stylesheets`] and every
/// `<script>` as [`Page::scripts`]. Relative `href`/`src` values are resolved
/// against the document's final URL. A stylesheet or script that fails to
/// load is skipped with a logged warning; it does not fail the page.
/// Every distinct `<img src>` is downloaded as bytes into
/// [`PageResources::images`]; images that fail to load are left out, which
/// layout shows as broken images. Once the stylesheets are in, each
/// top-level `@font-face` rule's first `src` URL that loads (relative to its
/// stylesheet's URL, skipping `local()` and unsupported `format()` hints) is
/// downloaded into [`PageResources::fonts`]. A page served over a non-`byui:` scheme may
/// not pull `byui:` or `file:` subresources.
///
/// Limitation: CSS background images are not fetched and `srcset`/`<picture>`
/// sources are ignored. Font loads use the document origin and enforce CORS,
/// including after redirects. Local-file documents are rendered statically:
/// active HTML is removed and no subresources are requested.
pub async fn load_page(controller: &RequestController, address: &str) -> Result<Page, LoadError> {
    load_page_timed(controller, address).await.0
}

/// [`load_page`], also returning a DevTools Performance timeline of the load.
///
/// The timeline holds one [`EventCategory::Network`] event per download (the
/// document, then each remote stylesheet and script, including failed ones)
/// and one [`EventCategory::Parse`] event for parsing the document's HTML to
/// discover subresources. It is returned even when the load fails, covering
/// the work done before the failure.
pub async fn load_page_timed(
    controller: &RequestController,
    address: &str,
) -> (Result<Page, LoadError>, Vec<TimelineEvent>) {
    load_page_observed(controller, address, None).await
}

/// [`load_page_timed`] that also reports the ID of the main document's
/// request through `on_main_request` before it is sent.
///
/// Callers use the ID to match the document's network events, such as the
/// redirects that should update the address bar. Subresource requests are
/// never reported. HTTP(S) navigations and same-origin subresources use session
/// cookies when permission allows. Cross-origin subresource cookies remain
/// disabled until the loader can consume trusted no-CORS bodies separately
/// from script-visible opaque responses.
pub async fn load_page_observed(
    controller: &RequestController,
    address: &str,
    on_main_request: Option<&(dyn Fn(u64) + Sync)>,
) -> (Result<Page, LoadError>, Vec<TimelineEvent>) {
    load_page_observed_from(controller, address, on_main_request, None).await
}

async fn load_page_observed_from(
    controller: &RequestController,
    address: &str,
    on_main_request: Option<&(dyn Fn(u64) + Sync)>,
    initiating_document: Option<&Url>,
) -> (Result<Page, LoadError>, Vec<TimelineEvent>) {
    let timeline = Mutex::new(Vec::new());
    // The main document is always the first text fetch; subresources follow.
    let main_pending = std::sync::atomic::AtomicBool::new(true);
    let document_url: Mutex<Option<Url>> = Mutex::new(None);
    let document_policy: Mutex<Option<net::DocumentPolicy>> = Mutex::new(None);
    let report_main = |request: &mut Request| {
        if let Some(on_main_request) = on_main_request {
            on_main_request(request.id());
        }
    };
    let report_main: &(dyn Fn(&mut Request) + Sync) = &report_main;
    let result = load_page_with(
        address,
        |url, destination, integrity| {
            let is_main = main_pending.swap(false, std::sync::atomic::Ordering::SeqCst);
            let document_url = &document_url;
            let document_policy = &document_policy;
            async move {
                let client = document_url.lock().expect("document URL lock").clone();
                let policy = document_policy
                    .lock()
                    .expect("document policy lock")
                    .clone();
                let fetched = fetch_document(
                    controller,
                    url,
                    destination,
                    is_main.then_some(report_main),
                    if is_main {
                        initiating_document
                    } else {
                        client.as_ref()
                    },
                    is_main,
                    policy,
                    integrity,
                )
                .await?;
                if is_main {
                    *document_url.lock().expect("document URL lock") = Some(fetched.url.clone());
                    *document_policy.lock().expect("document policy lock") = fetched.policy.clone();
                }
                Ok(fetched)
            }
        },
        |url, destination| {
            let document_url = &document_url;
            let document_policy = &document_policy;
            async move {
                let client = document_url.lock().expect("document URL lock").clone();
                let policy = document_policy
                    .lock()
                    .expect("document policy lock")
                    .clone();
                fetch_bytes(controller, url, client.as_ref(), destination, policy).await
            }
        },
        &timeline,
    )
    .await;
    (result, timeline.into_inner().unwrap_or_default())
}

/// Appends `event` to `timeline`.
fn push_event(timeline: &Mutex<Vec<TimelineEvent>>, event: TimelineEvent) {
    if let Ok(mut timeline) = timeline.lock() {
        timeline.push(event);
    }
}

/// `"Download <name>"`, naming `url` by its last path segment (such as
/// `style.css`), or the whole URL when its path has no file name.
fn download_label(url: &Url) -> String {
    let name = url
        .path_segments()
        .and_then(|mut segments| segments.next_back())
        .filter(|segment| !segment.is_empty())
        .map_or_else(|| url.to_string(), str::to_owned);
    format!("Download {name}")
}

/// [`load_page`] with the fetch steps injected so tests need no network:
/// `fetch` downloads text (the document, stylesheets, scripts) for a request
/// destination (`document` for the page itself) and
/// `fetch_bytes` binary files (images). Each stage's timing is appended to
/// `timeline`.
async fn load_page_with<F, Fut, G, GFut>(
    address: &str,
    fetch: F,
    fetch_bytes: G,
    timeline: &Mutex<Vec<TimelineEvent>>,
) -> Result<Page, LoadError>
where
    F: Fn(Url, RequestDestination, Option<String>) -> Fut + Sync,
    Fut: Future<Output = Result<Fetched, LoadError>> + Send,
    G: Fn(Url, RequestDestination) -> GFut,
    GFut: Future<Output = Result<Fetched<Vec<u8>>, LoadError>>,
{
    let started = Instant::now();
    let url = normalize_address(address).inspect_err(|error| {
        log::error!("page load failed for {:?}: {error}", address.trim());
    })?;
    log::info!("navigation started: {url}");
    let download_started = Instant::now();
    // The page itself is a navigation, whose destination is `document`
    // (Fetch §2.2.5); servers' `Accept-CH` opt-ins apply to it.
    let main = fetch(url.clone(), RequestDestination::Document, None).await;
    push_event(
        timeline,
        TimelineEvent::since(
            EventCategory::Network,
            download_label(&url),
            download_started,
        ),
    );
    let mut main = main.inspect_err(|error| {
        log::error!("page load failed for {url}: {error}");
    })?;
    main.body =
        crate::document_security::sanitize_html(&main.body, &main.url, main.policy.as_ref());
    log::trace!("parsing document {}: {} bytes", main.url, main.body.len());
    let (document, parse) = TimelineEvent::measure(EventCategory::Parse, "Parse HTML", || {
        html::parse_raw_html(&main.body)
    });
    push_event(timeline, parse);

    let mut sheet_slots = Vec::new();
    // The element and `href` behind each sheet slot.
    let mut sheet_owners: Vec<(html::NodeID, Option<String>)> = Vec::new();
    let mut script_slots = Vec::new();
    let mut image_sources: Vec<String> = Vec::new();
    let nodes = (0..)
        .map(html::NodeID::new)
        .map_while(|id| document.get_node(id).map(|node| (id, node)));
    for (id, node) in nodes {
        if main.url.scheme() == "file" {
            continue;
        }
        let html::NodeKind::Element(element) = node.get_kind() else {
            continue;
        };
        let attributes = element.get_attributes();
        let inline = || document.text_content(id).unwrap_or_default();
        match element.get_name().as_str() {
            "link" => {
                let rel = attribute(attributes, "rel").unwrap_or_default();
                let has_rel = |wanted: &str| {
                    rel.split_ascii_whitespace()
                        .any(|token| token.eq_ignore_ascii_case(wanted))
                };
                // Alternate style sheets are not applied unless the user
                // selects them (HTML 4.6.7.1); the browser has no selector.
                let is_stylesheet = has_rel("stylesheet") && !has_rel("alternate");
                if let (true, Some(href), false) = (
                    is_stylesheet,
                    attribute(attributes, "href"),
                    attribute(attributes, "disabled").is_some(),
                ) {
                    let integrity = attribute(attributes, "integrity").map(str::to_owned);
                    let requires_integrity = main.policy.as_ref().is_some_and(|policy| {
                        crate::document_policy::requires_subresource_integrity(
                            policy,
                            RequestDestination::Style,
                        )
                    });
                    sheet_slots.push((
                        remote_slot(
                            subresource_url(&main.url, href),
                            integrity,
                            requires_integrity,
                            "style",
                        ),
                        media_condition(attribute(attributes, "media")),
                    ));
                    sheet_owners.push((id, Some(href.to_owned())));
                }
            }
            "style" if attribute(attributes, "disabled").is_none() => {
                sheet_slots.push((
                    Slot::Inline(
                        if main.policy.as_ref().is_none_or(|policy| {
                            crate::document_policy::allows_inline(policy, RequestDestination::Style)
                        }) {
                            inline()
                        } else {
                            String::new()
                        },
                    ),
                    media_condition(attribute(attributes, "media")),
                ));
                sheet_owners.push((id, None));
            }
            "video" if *element.get_namespace() == html::Namespace::Html => {
                // A video's `poster` is the only picture it shows; layout
                // looks it up by the trimmed attribute text, like `<img src>`.
                let poster = attribute(attributes, "poster").map_or("", str::trim);
                if !poster.is_empty() && !image_sources.iter().any(|known| known == poster) {
                    image_sources.push(poster.to_owned());
                }
            }
            "img" if *element.get_namespace() == html::Namespace::Html => {
                // Layout looks images up by the trimmed attribute text.
                let src = attribute(attributes, "src").unwrap_or_default().trim();
                if !src.is_empty() && !image_sources.iter().any(|known| known == src) {
                    image_sources.push(src.to_owned());
                }
            }
            "script" => {
                let integrity = attribute(attributes, "integrity").map(str::to_owned);
                let requires_integrity = main.policy.as_ref().is_some_and(|policy| {
                    crate::document_policy::requires_subresource_integrity(
                        policy,
                        RequestDestination::Script,
                    )
                });
                script_slots.push((
                    match attribute(attributes, "src") {
                        Some(src) => remote_slot(
                            subresource_url(&main.url, src).and_then(|url| {
                                if main.policy.as_ref().is_none_or(|policy| {
                                    crate::document_policy::allows_parser_inserted_script(
                                        policy,
                                        attribute(attributes, "nonce"),
                                    )
                                }) {
                                    Ok(url)
                                } else {
                                    Err(format!(
                                        "{url} is a parser-inserted script without a matching \
                                         nonce under 'strict-dynamic'"
                                    ))
                                }
                            }),
                            integrity,
                            requires_integrity,
                            "script",
                        ),
                        None => Slot::Inline(
                            if main.policy.as_ref().is_none_or(|policy| {
                                crate::document_policy::allows_inline_script(
                                    policy,
                                    attribute(attributes, "nonce"),
                                )
                            }) {
                                inline()
                            } else {
                                String::new()
                            },
                        ),
                    },
                    None,
                ))
            }
            _ => {}
        }
    }

    log::debug!(
        "subresources discovered in {}: {} stylesheets, {} scripts, {} images",
        main.url,
        sheet_slots.len(),
        script_slots.len(),
        image_sources.len()
    );
    let (stylesheets, scripts, images) = futures_util::future::join3(
        resolve_slots(
            &fetch,
            sheet_slots,
            "stylesheet",
            false,
            &main.url,
            timeline,
        ),
        resolve_slots(&fetch, script_slots, "script", true, &main.url, timeline),
        fetch_images(&fetch_bytes, &main.url, image_sources.clone(), timeline),
    )
    .await;
    // Each element's sheet, its imports expanded before it and its url()s
    // made absolute against the URL each part came from.
    let mut elements = Vec::with_capacity(sheet_owners.len());
    let mut flattened: Vec<LoadedSheet> = Vec::new();
    for ((node, href), sheet) in sheet_owners.into_iter().zip(stylesheets) {
        let Some(sheet) = sheet else {
            elements.push(crate::ElementStylesheet {
                node: node.get(),
                href,
                url: String::new(),
                sources: None,
            });
            continue;
        };
        let url = sheet.0.to_string();
        let parts: Vec<LoadedSheet> = expand_imports(&fetch, vec![sheet], timeline)
            .await
            .into_iter()
            .map(|(base, source, media)| {
                let source = absolute_css_urls(&source, &base);
                (base, source, media)
            })
            .collect();
        elements.push(crate::ElementStylesheet {
            node: node.get(),
            href,
            url,
            sources: Some(parts.iter().map(|(_, source, _)| source.clone()).collect()),
        });
        flattened.extend(parts);
    }
    let stylesheets = flattened;
    let wrapped: Vec<String> = stylesheets
        .iter()
        .map(|(_, source, media)| match media {
            Some(media) => format!("@media {media} {{\n{source}\n}}"),
            None => source.clone(),
        })
        .collect();
    let backgrounds = if main.url.scheme() == "file" {
        Vec::new()
    } else {
        background_image_sources(&document, &main.body, &wrapped, &image_sources)
    };
    let (fonts, background_images) = futures_util::future::join(
        fetch_fonts(&fetch_bytes, &stylesheets, timeline),
        fetch_images(&fetch_bytes, &main.url, backgrounds, timeline),
    )
    .await;
    let mut images = images;
    images.extend(background_images);
    log::debug!(
        "subresources loaded: {} stylesheets, {} scripts, {} images, {} fonts",
        stylesheets.len(),
        scripts.len(),
        images.len(),
        fonts.len()
    );
    let stylesheets = wrapped;
    let scripts = scripts
        .into_iter()
        .flatten()
        .map(|(_, source, _)| source)
        .collect();
    log::info!(
        "page loaded: {} ({} ms)",
        main.url,
        started.elapsed().as_millis()
    );
    Ok(Page {
        url: main.url.to_string(),
        html: main.body,
        stylesheets,
        scripts,
        resources: PageResources {
            document_policy: main.policy.map(Arc::new),
            images: images.into(),
            fonts: fonts.into(),
            character_encoding: main.encoding,
            stylesheet_elements: (main.url.scheme() != "file").then(|| elements.into()),
        },
    })
}

/// Fetches imported stylesheets and places them before the stylesheet that
/// imports them, as required by the cascade. Import URLs resolve against the
/// containing stylesheet's final response URL.
type LoaderFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

fn expand_imports<'a, F, Fut>(
    fetch: &'a F,
    sheets: Vec<LoadedSheet>,
    timeline: &'a Mutex<Vec<TimelineEvent>>,
) -> LoaderFuture<'a, Vec<LoadedSheet>>
where
    F: Fn(Url, RequestDestination, Option<String>) -> Fut + Sync + 'a,
    Fut: Future<Output = Result<Fetched, LoadError>> + Send + 'a,
{
    Box::pin(async move {
        let mut output = Vec::new();
        let mut active = HashSet::new();
        for sheet in sheets {
            expand_one(fetch, sheet, timeline, &mut active, 0, &mut output).await;
        }
        output
    })
}

fn expand_one<'a, F, Fut>(
    fetch: &'a F,
    sheet: LoadedSheet,
    timeline: &'a Mutex<Vec<TimelineEvent>>,
    active: &'a mut HashSet<String>,
    depth: usize,
    output: &'a mut Vec<LoadedSheet>,
) -> LoaderFuture<'a, ()>
where
    F: Fn(Url, RequestDestination, Option<String>) -> Fut + Sync + 'a,
    Fut: Future<Output = Result<Fetched, LoadError>> + Send + 'a,
{
    Box::pin(async move {
        let (base, source, media) = sheet;
        let sheet_key = base.as_str().to_owned();
        if !active.insert(sheet_key.clone()) {
            log::warn!("skipping cyclic CSS @import {base}");
            return;
        }
        if depth < 32 {
            let imports = css::parse_stylesheet(&source)
                .at_rules
                .into_iter()
                .filter(|rule| rule.name == "import")
                .filter_map(|rule| import_reference(&rule.prelude))
                .collect::<Vec<_>>();
            for reference in imports {
                let url = match subresource_url(&base, &reference) {
                    Ok(url) => url,
                    Err(reason) => {
                        log::warn!("skipping CSS @import {reference:?}: {reason}");
                        continue;
                    }
                };
                let started = Instant::now();
                let result = fetch(url.clone(), RequestDestination::Style, None).await;
                push_event(
                    timeline,
                    TimelineEvent::since(EventCategory::Network, download_label(&url), started),
                );
                match result {
                    Ok(fetched) => {
                        expand_one(
                            fetch,
                            (fetched.url, fetched.body, media.clone()),
                            timeline,
                            active,
                            depth + 1,
                            output,
                        )
                        .await;
                    }
                    Err(error) => log::warn!("skipping CSS @import {url}: {error}"),
                }
            }
        }
        output.push((base, source, media));
        active.remove(&sheet_key);
    })
}

/// Reads the URL token at the start of an `@import` prelude. Media conditions
/// remain attached to the rule in the parser but are currently not evaluated.
fn import_reference(prelude: &str) -> Option<String> {
    let prelude = prelude.trim();
    if let Some(rest) = prelude
        .get(..4)
        .filter(|prefix| prefix.eq_ignore_ascii_case("url("))
        .and_then(|_| prelude.get(4..))
    {
        let end = rest.find(')')?;
        return Some(rest[..end].trim().trim_matches(['\'', '"']).to_owned());
    }
    let quote = prelude.chars().next()?;
    if quote != '\'' && quote != '"' {
        return None;
    }
    let end = prelude[1..].find(quote)? + 1;
    Some(prelude[1..end].to_owned())
}

/// Downloads each image `src` (resolved against `base`) concurrently,
/// returning the ones that loaded in `sources` order. Failures are logged
/// and left out. Each download is appended to `timeline`.
async fn fetch_images<G, GFut>(
    fetch_bytes: &G,
    base: &Url,
    sources: Vec<String>,
    timeline: &Mutex<Vec<TimelineEvent>>,
) -> Vec<ImageResource>
where
    G: Fn(Url, RequestDestination) -> GFut,
    GFut: Future<Output = Result<Fetched<Vec<u8>>, LoadError>>,
{
    let fetched = join_all(sources.into_iter().map(|src| async move {
        let url = match subresource_url(base, &src) {
            Ok(url) => url,
            Err(reason) => {
                log::warn!("skipping image {src:?}: {reason}");
                return None;
            }
        };
        let started = Instant::now();
        let result = fetch_bytes(url.clone(), RequestDestination::Image).await;
        push_event(
            timeline,
            TimelineEvent::since(EventCategory::Network, download_label(&url), started),
        );
        match result {
            Ok(fetched) => {
                log::debug!("fetched image {url}: {} bytes", fetched.body.len());
                Some(ImageResource {
                    src,
                    url: fetched.url.to_string(),
                    bytes: fetched.body.into(),
                })
            }
            Err(error) => {
                log::warn!("skipping image {url}: {error}");
                None
            }
        }
    }))
    .await;
    fetched.into_iter().flatten().collect()
}

/// The most `url()` background images one page load fetches.
const MAX_BACKGROUND_IMAGES: usize = 64;

/// Rewrites the relative `url()`s of the style sheet `source` to absolute
/// URLs against `base`, the sheet's own URL (the document's for inline
/// sheets). Computed values do not remember which sheet they came from, so
/// this is what lets an imported or linked sheet's `url(images/a.png)` load
/// from the sheet's directory (CSS Values 4 §4.5.1). `data:` URLs and
/// fragment-only references are left alone.
fn absolute_css_urls(source: &str, base: &Url) -> String {
    webapis::absolutize_css_urls(source, base)
}

/// The `url()` background images the document's elements and their
/// `::before`/`::after` use with `stylesheets` applied: each computed
/// `background-image` URL as layout keys it (`layout::ImageKey::Src`, the
/// text [`css::url_argument`] reads), in document order, without
/// duplicates or the `<img>` sources in `known`, at most
/// [`MAX_BACKGROUND_IMAGES`]. Relative URLs from style sheets were already
/// made absolute by [`absolute_css_urls`]; those from `style` attributes
/// resolve against the document like `<img src>`.
///
/// Limitation: styles are computed once for the loaded document, without
/// `:hover` or other dynamic state, so images that only later states or
/// script-built elements use are not fetched.
fn background_image_sources(
    document: &html::HTMLDocument,
    html: &str,
    stylesheets: &[String],
    known: &[String],
) -> Vec<String> {
    let mentions_url = |text: &str| text.to_ascii_lowercase().contains("url(");
    if !mentions_url(html) && !stylesheets.iter().any(|source| mentions_url(source)) {
        return Vec::new();
    }
    let sheets: Vec<css::Stylesheet> = stylesheets
        .iter()
        .map(|source| css::parse_stylesheet(source))
        .collect();
    let styles = css::style_document(document, &sheets);
    let mut sources: Vec<String> = Vec::new();
    let nodes = (0..document.get_nodes_count()).map(html::NodeID::new);
    for node in nodes {
        let pseudo = [css::PseudoElement::Before, css::PseudoElement::After]
            .into_iter()
            .filter_map(|which| styles.pseudo_declarations_for(node, which))
            .flat_map(|declarations| {
                declarations
                    .iter()
                    .filter(|declaration| {
                        matches!(
                            declaration.property.as_str(),
                            "background-image" | "mask-image"
                        )
                    })
                    .map(|declaration| declaration.value.as_str())
            });
        let values = ["background-image", "mask-image"]
            .into_iter()
            .filter_map(|property| styles.value_for(node, property))
            .chain(pseudo);
        for url in values.flat_map(css::background_image_urls) {
            if sources.len() >= MAX_BACKGROUND_IMAGES {
                log::warn!(
                    "page uses more than {MAX_BACKGROUND_IMAGES} background images; \
                     the rest are not loaded"
                );
                return sources;
            }
            if !known.contains(&url) && !sources.contains(&url) {
                sources.push(url);
            }
        }
    }
    sources
}

/// Downloads the web fonts of every `@font-face` rule in `stylesheets`
/// (each paired with the URL its relative URLs resolve against), trying
/// each rule's loadable `src` URLs in order until one downloads. Rules are
/// fetched concurrently; results keep stylesheet and rule order. Each
/// download is appended to `timeline`.
async fn fetch_fonts<G, GFut>(
    fetch_bytes: &G,
    stylesheets: &[LoadedSheet],
    timeline: &Mutex<Vec<TimelineEvent>>,
) -> Vec<FontResource>
where
    G: Fn(Url, RequestDestination) -> GFut,
    GFut: Future<Output = Result<Fetched<Vec<u8>>, LoadError>>,
{
    let rules = stylesheets
        .iter()
        // Skip parsing sheets that cannot contain a rule.
        .filter(|(_, source, _)| source.to_ascii_lowercase().contains("@font-face"))
        .flat_map(|(base, source, _)| {
            css::font_face_rules(&css::parse_stylesheet(source))
                .into_iter()
                .map(move |rule| (base, rule))
        });
    let fetched = join_all(rules.map(|(base, rule)| async move {
        for source in rule
            .sources
            .iter()
            .filter(|source| source.is_loadable_url())
        {
            let css::FontSource::Url { url, .. } = source else {
                continue;
            };
            let url = match subresource_url(base, url) {
                Ok(url) => url,
                Err(reason) => {
                    log::warn!("skipping font {url:?} for {:?}: {reason}", rule.family);
                    continue;
                }
            };
            let started = Instant::now();
            let result = fetch_bytes(url.clone(), RequestDestination::Font).await;
            push_event(
                timeline,
                TimelineEvent::since(EventCategory::Network, download_label(&url), started),
            );
            match result {
                Ok(fetched) => {
                    log::debug!(
                        "fetched font {url} for {:?}: {} bytes",
                        rule.family,
                        fetched.body.len()
                    );
                    return Some(FontResource {
                        family: rule.family.clone(),
                        weight: rule.weight,
                        italic: rule.italic,
                        url: fetched.url.to_string(),
                        bytes: fetched.body.into(),
                    });
                }
                Err(error) => log::warn!("font {url} for {:?} failed: {error}", rule.family),
            }
        }
        log::warn!("no source of @font-face {:?} loaded", rule.family);
        None
    }))
    .await;
    fetched.into_iter().flatten().collect()
}

/// A fetched stylesheet or script: its final URL, source text, and the media
/// query list that gates it (see [`media_condition`]).
type LoadedSheet = (Url, String, Option<String>);

/// The media query list of a `media` attribute that restricts a stylesheet,
/// or `None` when the sheet always applies; the same rule the live document
/// applies (see [`webapis::stylesheet_media_condition`]).
fn media_condition(media: Option<&str>) -> Option<String> {
    webapis::stylesheet_media_condition(media)
}

/// A stylesheet or script as found in the document, before fetching.
enum Slot {
    Inline(String),
    /// `Err` holds a diagnostic for a link that could not be resolved.
    Remote {
        url: Result<Url, String>,
        integrity: Option<String>,
    },
}

fn remote_slot(
    url: Result<Url, String>,
    integrity: Option<String>,
    integrity_required: bool,
    kind: &str,
) -> Slot {
    if integrity_required && integrity.is_none() {
        return Slot::Remote {
            url: Err(format!(
                "CSP require-sri-for requires integrity metadata for {kind}"
            )),
            integrity: None,
        };
    }
    Slot::Remote { url, integrity }
}

/// Resolves `reference` against `base`, rejecting local schemes a remote page
/// must not reach.
pub(crate) fn subresource_url(base: &Url, reference: &str) -> Result<Url, String> {
    let url = base.join(reference).map_err(|error| error.to_string())?;
    if base.scheme() != "byui" && matches!(url.scheme(), "byui" | "file") {
        return Err(format!(
            "{} pages may not load {} URLs",
            base.scheme(),
            url.scheme()
        ));
    }
    Ok(url)
}

/// Fetches the remote slots concurrently and returns every source in slot
/// order, paired with its URL: the final response URL for a fetched slot,
/// `document` for inline ones. A failed slot is `None`, or an empty string
/// when `keep_gap` is set so scripts stay aligned with their `<script>`
/// elements. Each download, successful or not, is appended to
/// `timeline`.
async fn resolve_slots<F, Fut>(
    fetch: &F,
    slots: Vec<(Slot, Option<String>)>,
    kind: &str,
    keep_gap: bool,
    document: &Url,
    timeline: &Mutex<Vec<TimelineEvent>>,
) -> Vec<Option<LoadedSheet>>
where
    F: Fn(Url, RequestDestination, Option<String>) -> Fut,
    Fut: Future<Output = Result<Fetched, LoadError>>,
{
    let fetched = join_all(slots.into_iter().map(|(slot, media)| async move {
        match slot {
            Slot::Inline(text) => Some((document.clone(), text, media)),
            Slot::Remote {
                url: Err(reason), ..
            } => {
                log::warn!("skipping {kind}: {reason}");
                None
            }
            Slot::Remote {
                url: Ok(url),
                integrity,
            } => {
                let started = Instant::now();
                let fetched = fetch(
                    url.clone(),
                    if kind == "script" {
                        RequestDestination::Script
                    } else {
                        RequestDestination::Style
                    },
                    integrity,
                )
                .await;
                push_event(
                    timeline,
                    TimelineEvent::since(EventCategory::Network, download_label(&url), started),
                );
                match fetched {
                    Ok(fetched) => {
                        log::debug!("fetched {kind} {url}: {} bytes", fetched.body.len());
                        Some((fetched.url, fetched.body, media))
                    }
                    Err(error) => {
                        log::warn!("skipping {kind} {url}: {error}");
                        None
                    }
                }
            }
        }
    }))
    .await;
    fetched
        .into_iter()
        .map(|source| source.or_else(|| keep_gap.then(|| (document.clone(), String::new(), None))))
        .collect()
}

/// Builds the built-in page shown when loading `address` fails.
///
/// Both the address and the error text are HTML-escaped, so a hostile URL
/// cannot inject markup into the error page.
pub fn error_page(address: &str, error: &LoadError) -> Page {
    let explanation = match error {
        LoadError::InvalidUrl { .. } => "Check the website address and try again.",
        LoadError::Status { .. } => {
            "The website returned an error. It may be temporarily unavailable."
        }
        LoadError::Request(_) => {
            "We couldn't load this website. Check the address or your internet connection and try again."
        }
    };
    Page {
        url: String::new(),
        html: format!(
            r##"<html><head><title>This page can't be reached</title></head><body>
             <main><svg class="error-icon" xmlns="http://www.w3.org/2000/svg"
             width="48" height="48" viewBox="0 0 48 48" role="img" aria-label="Warning">
             <path d="M24 5 L45 42 H3 Z" fill="none" stroke="#3988ce" stroke-width="3"
             stroke-linejoin="round"/>
             <path d="M24 18 V29" fill="none" stroke="#3988ce" stroke-width="3"
             stroke-linecap="round"/>
             <circle cx="24" cy="35" r="1.8" fill="#3988ce"/></svg>
             <h1>This page can't be reached</h1><p>{explanation}</p>
             <button id="browser-error-retry" type="button">Retry</button>
             <h2>Website address</h2><p class="failed-url">{}</p>
             <h2>Details</h2><p class="details">{}</p></main></body></html>"##,
            escape_html(address),
            escape_html(&error.to_string()),
        ),
        stylesheets: vec![error_page_stylesheet(false)],
        scripts: Vec::new(),
        resources: PageResources::default(),
    }
}

/// Styles for the browser-owned error document in the selected appearance.
///
/// Callers may replace an error document's stylesheet when appearance changes.
/// This uses ordinary page CSS and does not override website styles.
pub fn error_page_stylesheet(dark: bool) -> String {
    let (background, text, muted, surface, button, button_text) = if dark {
        (
            "#24252a", "#eceef2", "#b0b8c7", "#30333c", "#4da3ff", "#121b29",
        )
    } else {
        (
            "#f4f5f8", "#1d2330", "#596375", "#e7ebf1", "#006eb6", "#ffffff",
        )
    };
    format!(
        "body {{ margin: 0; background-color: {background}; color: {text}; font-family: 'Browser Error UI', sans-serif; }}
         main {{ max-width: 560px; margin: 0 auto; padding: 48px 24px; }}
         h1 {{ font-size: 28px; line-height: 1.3; margin: 20px 0 16px; }}
         h2 {{ font-size: 14px; margin: 24px 0 8px; color: {muted}; }}
         p {{ font-size: 16px; line-height: 1.6; margin: 0 0 16px; }}
         .error-icon {{ display: block; width: 48px; height: 48px; }}
         .failed-url {{ background-color: {surface}; padding: 12px; border-radius: 8px; word-break: normal; }}
         button {{ font-family: 'Browser Error UI', sans-serif; background-color: {button}; color: {button_text}; border: 0; border-radius: 8px; padding: 10px 24px; font-size: 16px; cursor: pointer; }}
         .details {{ font-size: 13px; line-height: 1.5; color: {muted}; word-break: normal; }}"
    )
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Derives the renderer security context for a document served from `url`.
///
/// `http`, `https` and `byui` URLs with a host get their own origin (scheme,
/// host, effective port) with storage allowed, so `https://a.example` and
/// `https://b.example` never share `localStorage`, and `byui://welcome` keeps
/// the welcome page's origin. Anything else (empty, unparsable, `file:`,
/// `data:`, hostless) gets an opaque origin with storage denied, which
/// matches no real origin.
pub fn security_context_for_url(url: &str) -> RendererSecurityContext {
    security_context_for_url_with_policy(url, &PermissionPolicy::new())
}

/// Derives a renderer security context for `url`, applying explicit policy
/// decisions for origin-scoped storage.
///
/// Valid top-level `http`, `https`, and hostful `byui` documents receive
/// storage access when the policy has no recorded storage decision. An
/// explicit [`PermissionState::Denied`] decision overrides that default.
/// Opaque and unsafe documents remain denied regardless of policy decisions.
pub fn security_context_for_url_with_policy(
    url: &str,
    policy: &PermissionPolicy,
) -> RendererSecurityContext {
    if let Ok(url) = Url::parse(url)
        && matches!(url.scheme(), "http" | "https" | "byui")
        && let Some(host) = url.host_str()
        && !host.is_empty()
    {
        let origin = Origin::new(url.scheme(), host, url.port());
        let permissions = [
            PermissionKind::Storage,
            PermissionKind::Cookies,
            PermissionKind::Geolocation,
        ]
        .into_iter()
        .map(|permission| {
            // Like mainstream browsers, storage (and HTTP(S) cookies) are
            // allowed until the user blocks them for the origin.
            let default = if permission == PermissionKind::Storage
                || (permission == PermissionKind::Cookies
                    && matches!(url.scheme(), "http" | "https"))
            {
                PermissionState::Granted
            } else {
                PermissionState::Denied
            };
            (
                permission,
                policy.decision(&origin, permission).unwrap_or(default),
            )
        })
        .collect::<Vec<_>>();
        log::debug!("security context derived: origin {origin:?}, permissions from policy");
        return RendererSecurityContext::with_permissions(origin, permissions);
    }
    log::debug!("security context derived: opaque origin, storage denied");
    RendererSecurityContext::new(Origin::opaque(), StoragePermission::Denied)
}

/// The outcome of one [`PageLoader::load`] call.
#[derive(Debug)]
pub struct Navigation {
    /// The final post-redirect URL on success; otherwise the normalized URL
    /// that was requested, or the trimmed typed text when it was not a valid
    /// URL.
    pub address: String,
    /// The loaded page, or why loading failed.
    pub result: Result<Page, LoadError>,
    /// Downloads and parsing done during the load, for the DevTools
    /// Performance panel; see [`load_page_timed`].
    pub timeline: Vec<TimelineEvent>,
    /// Fetch-engine lifecycle events captured while the navigation loaded.
    pub network_events: Vec<NetworkEvent>,
}

/// Reports the redirects of one navigation's main document request.
struct RedirectWatch {
    /// ID of the main document request; 0 until it is known.
    request_id: AtomicU64,
    /// The most recent redirect target, if any hop was followed.
    last_target: Mutex<Option<String>>,
    /// Called with each redirect target, in order, on a runtime thread.
    on_redirect: Box<dyn Fn(String) + Send + Sync>,
}

/// Thread-safe, best-effort collection of one loader's diagnostic events.
#[derive(Default)]
struct NetworkEventCollector {
    events: Mutex<Vec<NetworkEvent>>,
    watches: Mutex<Vec<Arc<RedirectWatch>>>,
}

impl NetworkEventCollector {
    fn take(&self) -> Vec<NetworkEvent> {
        std::mem::take(
            &mut *self
                .events
                .lock()
                .unwrap_or_else(|poison| poison.into_inner()),
        )
    }

    fn watch(&self, watch: &Arc<RedirectWatch>) {
        if let Ok(mut watches) = self.watches.lock() {
            watches.push(Arc::clone(watch));
        }
    }

    fn unwatch(&self, watch: &Arc<RedirectWatch>) {
        if let Ok(mut watches) = self.watches.lock() {
            watches.retain(|known| !Arc::ptr_eq(known, watch));
        }
    }
}

impl NetworkObserver for NetworkEventCollector {
    fn observe(&self, event: NetworkEvent) {
        if event.phase == NetworkPhase::Redirect
            && let Some(target) = &event.redirect_target
            && let Ok(watches) = self.watches.lock()
        {
            for watch in watches.iter() {
                if watch.request_id.load(Ordering::SeqCst) == event.request_id {
                    if let Ok(mut last) = watch.last_target.lock() {
                        *last = Some(target.clone());
                    }
                    (watch.on_redirect)(target.clone());
                }
            }
        }
        if let Ok(mut events) = self.events.lock() {
            events.push(event);
        }
    }
}

/// Loads pages on a background Tokio runtime so a UI thread never blocks.
///
/// Dropping the loader shuts the runtime down and cancels loads in flight.
pub struct PageLoader {
    runtime: tokio::runtime::Runtime,
    controller: Arc<RequestController>,
    network_events: Arc<NetworkEventCollector>,
}

impl PageLoader {
    /// Starts the background runtime and builds a request controller.
    ///
    /// Fails only if the operating system refuses to start the runtime.
    pub fn new() -> io::Result<Self> {
        Self::with_runtime(&crate::BrowserRuntime::in_memory())
    }

    /// Like [`Self::new`], sending the client hints that origins opt in to
    /// from `client_hints`, which the browser UI shares to update the user's
    /// preferences (such as the color scheme) and which records the
    /// opt-ins. The loader owns an isolated in-memory browser session; use
    /// [`Self::with_runtime_and_client_hints`] to share cookies and
    /// permissions with script controllers.
    pub fn with_client_hints(client_hints: Arc<net::ClientHints>) -> io::Result<Self> {
        Self::with_runtime_and_client_hints(&crate::BrowserRuntime::in_memory(), client_hints)
    }

    /// Starts a loader whose cookie checks use the browser's current policy.
    ///
    /// This compatibility constructor owns an isolated cookie jar. Use
    /// [`Self::with_runtime`] to share both policy and cookies across page and
    /// script controllers. Fails if the background runtime cannot start.
    pub fn with_permission_policy(policy: Arc<RwLock<PermissionPolicy>>) -> io::Result<Self> {
        let network_events = Arc::new(NetworkEventCollector::default());
        Ok(Self {
            runtime: tokio::runtime::Runtime::new()?,
            controller: crate::request_controller_with_observer_and_policy(
                None,
                Some(network_events.clone()),
                policy,
            ),
            network_events,
        })
    }

    /// Creates a loader sharing the runtime's session cookies and permissions.
    /// Keep the runtime for subsequent navigations and script controllers.
    /// No client hints are sent; see [`Self::with_runtime_and_client_hints`].
    /// Fails when the operating system cannot start the background runtime.
    pub fn with_runtime(runtime: &crate::BrowserRuntime) -> io::Result<Self> {
        let network_events = Arc::new(NetworkEventCollector::default());
        Ok(Self {
            runtime: tokio::runtime::Runtime::new()?,
            controller: runtime
                .request_controller_with_observer(None, Some(network_events.clone())),
            network_events,
        })
    }

    /// [`Self::with_runtime`] that also sends the client hints origins opt in
    /// to from `client_hints`, which the browser UI shares to update the
    /// user's preferences (such as the color scheme) and which records the
    /// opt-ins from document responses. Fails when the operating system
    /// cannot start the background runtime.
    pub fn with_runtime_and_client_hints(
        runtime: &crate::BrowserRuntime,
        client_hints: Arc<net::ClientHints>,
    ) -> io::Result<Self> {
        let network_events = Arc::new(NetworkEventCollector::default());
        Ok(Self {
            runtime: tokio::runtime::Runtime::new()?,
            controller: runtime.request_controller_with_client_hints(
                Some(network_events.clone()),
                Some(client_hints),
            ),
            network_events,
        })
    }

    /// Removes cached HTTP responses and CORS-preflight permissions used by
    /// future page loads.
    ///
    /// Loads already in progress retain the responses they have received. The
    /// cache is process-local, so this does not affect persistent site data.
    pub fn clear_cache(&self) {
        self.controller.clear_cache();
    }

    /// Starts a direct browser-UI navigation to `address` and returns immediately.
    /// Page-initiated navigations must use [`Self::load_with_redirects_from`].
    ///
    /// `on_done` runs once, on a runtime thread, with the [`Navigation`]. It
    /// must not block; typically it forwards the result to the UI thread.
    pub fn load(&self, address: &str, on_done: impl FnOnce(Navigation) + Send + 'static) {
        self.load_with_redirects(address, |_| {}, on_done);
    }

    /// [`PageLoader::load`] that also reports every redirect the main
    /// document follows.
    ///
    /// `on_redirect` runs once per hop, in order, on a runtime thread, with
    /// the (credential-free) URL being redirected to, so a UI can show where
    /// the navigation is heading before it finishes. It must not block.
    /// Subresource redirects are not reported. A redirect chain that fails
    /// midway has still reported the hops it followed.
    pub fn load_with_redirects(
        &self,
        address: &str,
        on_redirect: impl Fn(String) + Send + Sync + 'static,
        on_done: impl FnOnce(Navigation) + Send + 'static,
    ) {
        self.load_with_redirects_from(address, None, on_redirect, on_done);
    }

    /// Loads a navigation using its initiating document for SameSite checks.
    ///
    /// Pass the currently displayed document's URL for links, script navigation,
    /// history, and reloads. Use None only for direct browser-UI navigations,
    /// such as an address typed by the user. An opaque/non-HTTP(S) initiating
    /// document disables navigation cookies. The URL must come from browser
    /// state, never a page-supplied referrer string. Redirect and completion
    /// callbacks have the same threading rules as [`Self::load_with_redirects`].
    pub fn load_with_redirects_from(
        &self,
        address: &str,
        initiating_document: Option<Url>,
        on_redirect: impl Fn(String) + Send + Sync + 'static,
        on_done: impl FnOnce(Navigation) + Send + 'static,
    ) {
        let controller = Arc::clone(&self.controller);
        let network_events = Arc::clone(&self.network_events);
        let typed = address.trim().to_owned();
        let address = address.to_owned();
        log::debug!("page load scheduled: {typed}");
        self.runtime.spawn(async move {
            let shown = normalize_address(&address).map_or(typed, |url| url.to_string());
            let watch = Arc::new(RedirectWatch {
                request_id: AtomicU64::new(0),
                last_target: Mutex::new(None),
                on_redirect: Box::new(on_redirect),
            });
            network_events.watch(&watch);
            let record_id = |id: u64| watch.request_id.store(id, Ordering::SeqCst);
            let (result, timeline) = load_page_observed_from(
                &controller,
                &address,
                Some(&record_id),
                initiating_document.as_ref(),
            )
            .await;
            network_events.unwatch(&watch);
            let shown = match &result {
                Ok(page) => page.url.clone(),
                // A failure after redirects names the last hop reached.
                Err(_) => watch
                    .last_target
                    .lock()
                    .ok()
                    .and_then(|last| last.clone())
                    .unwrap_or(shown),
            };
            on_done(Navigation {
                address: shown,
                result,
                timeline,
                network_events: network_events.take(),
            });
        });
    }
}

#[cfg(test)]
#[path = "load_security_tests.rs"]
mod security_tests;

#[cfg(test)]
#[path = "load_destination_coverage_tests.rs"]
mod destination_coverage_tests;

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, sync::Mutex};

    use crate::request_controller;

    use super::*;

    #[test]
    fn loader_uses_document_context_for_same_origin_resources_and_omits_cross_origin_credentials() {
        let document = Url::parse("https://site.test/final/page").unwrap();
        let same_origin = resource_request(
            &Url::parse("https://site.test/script.js").unwrap(),
            Some(&document),
            false,
        );
        assert_eq!(same_origin.environment().base_url.as_ref(), Some(&document));
        assert_eq!(
            same_origin.credentials_mode(),
            net::CredentialsMode::SameOrigin
        );
        let cross_origin = resource_request(
            &Url::parse("https://other.test/script.js").unwrap(),
            Some(&document),
            false,
        );
        assert_eq!(cross_origin.credentials_mode(), net::CredentialsMode::Omit);
        assert!(cross_origin.environment().origin.is_none());
        let navigation = resource_request(&document, None, true);
        assert!(navigation.is_document_navigation());
        let target = Url::parse("https://other.test/").unwrap();
        let link = resource_request(&target, Some(&document), true);
        assert_eq!(link.environment().base_url.as_ref(), Some(&document));
        assert!(link.is_document_navigation());
        assert_eq!(navigation.credentials_mode(), net::CredentialsMode::Include);
    }

    /// Serves `pages` by exact URL and records which URLs were requested.
    async fn serve(
        pages: &HashMap<&str, &str>,
        requested: &Mutex<Vec<String>>,
        url: Url,
    ) -> Result<Fetched, LoadError> {
        requested.lock().unwrap().push(url.to_string());
        match pages.get(url.as_str()) {
            Some(body) => Ok(Fetched {
                url,
                body: (*body).to_owned(),
                policy: None,
                encoding: None,
            }),
            None => Err(LoadError::Status {
                status: 404,
                status_text: "Not Found".into(),
            }),
        }
    }

    fn load(pages: &[(&str, &str)], address: &str) -> (Result<Page, LoadError>, Vec<String>) {
        let (result, requested, _) = load_timed(pages, address);
        (result, requested)
    }

    /// [`load`], also returning the Performance timeline.
    fn load_timed(
        pages: &[(&str, &str)],
        address: &str,
    ) -> (Result<Page, LoadError>, Vec<String>, Vec<TimelineEvent>) {
        let pages: HashMap<_, _> = pages.iter().copied().collect();
        let requested = Mutex::new(Vec::new());
        let timeline = Mutex::new(Vec::new());
        let result = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(load_page_with(
                address,
                |url, _, _| serve(&pages, &requested, url),
                |url, _| async {
                    let fetched = serve(&pages, &requested, url).await?;
                    Ok(Fetched {
                        url: fetched.url,
                        body: fetched.body.into_bytes(),
                        policy: None,
                        encoding: None,
                    })
                },
                &timeline,
            ));
        (
            result,
            requested.into_inner().unwrap(),
            timeline.into_inner().unwrap(),
        )
    }

    #[test]
    fn timeline_records_each_download_and_the_html_parse() {
        let (result, _, timeline) = load_timed(
            &[
                (
                    "https://example.test/",
                    r#"<link rel="stylesheet" href="style.css"><style>p{}</style><script src="app.js"></script><script src="gone.js"></script>"#,
                ),
                ("https://example.test/style.css", "p { color: red }"),
                ("https://example.test/app.js", "1"),
            ],
            "https://example.test/",
        );
        assert!(result.is_ok());
        let mut labels: Vec<_> = timeline
            .iter()
            .map(|event| (event.category, event.label.as_str()))
            .collect();
        labels.sort_by_key(|(_, label)| *label);
        assert_eq!(
            labels,
            [
                (EventCategory::Network, "Download app.js"),
                (EventCategory::Network, "Download gone.js"),
                (EventCategory::Network, "Download https://example.test/"),
                (EventCategory::Network, "Download style.css"),
                (EventCategory::Parse, "Parse HTML"),
            ],
            "inline <style> is not a download; failed downloads still appear"
        );
    }

    #[test]
    fn imports_load_relative_to_each_stylesheet_and_precede_the_importer() {
        let (result, requested) = load(
            &[
                (
                    "https://example.test/pages/index.html",
                    r#"<link rel="stylesheet" href="css/site.css">"#,
                ),
                (
                    "https://example.test/pages/css/site.css",
                    "@import \"base.css\"; .site { color: blue }",
                ),
                (
                    "https://example.test/pages/css/base.css",
                    "@import url('../nested.css'); .base { color: green }",
                ),
                (
                    "https://example.test/pages/nested.css",
                    ".nested { color: red }",
                ),
            ],
            "https://example.test/pages/index.html",
        );
        let page = result.expect("page loads");
        assert_eq!(
            page.stylesheets,
            [
                ".nested { color: red }",
                // Relative URLs are made absolute against each sheet.
                "@import url(\"https://example.test/pages/nested.css\"); .base { color: green }",
                "@import \"base.css\"; .site { color: blue }",
            ]
        );
        assert!(requested.contains(&"https://example.test/pages/css/base.css".to_owned()));
        assert!(requested.contains(&"https://example.test/pages/nested.css".to_owned()));
    }

    #[test]
    fn video_posters_are_fetched_as_images() {
        let (result, _) = load(
            &[
                (
                    "https://example.test/dir/page.html",
                    r#"<video poster="p.png" src="movie.mp4"></video><video poster=" p.png ">"#,
                ),
                ("https://example.test/dir/p.png", "PNG"),
            ],
            "https://example.test/dir/page.html",
        );
        let page = result.expect("page loads");
        let images: Vec<_> = page
            .resources
            .images
            .iter()
            .map(|i| i.src.as_str())
            .collect();
        assert_eq!(images, ["p.png"]);
    }

    #[test]
    fn images_are_fetched_once_per_src_and_failures_are_skipped() {
        let (result, requested) = load(
            &[
                (
                    "https://example.test/dir/page.html",
                    r#"<img src=" a.png "><img src="a.png"><img src="gone.png"><img><img src="">
                       <svg><img src="not-html.png"></svg><img src="/top.svg">"#,
                ),
                ("https://example.test/dir/a.png", "PNG"),
                ("https://example.test/top.svg", "<svg/>"),
            ],
            "https://example.test/dir/page.html",
        );
        let page = result.expect("page loads");
        let images: Vec<_> = page
            .resources
            .images
            .iter()
            .map(|image| (image.src.as_str(), image.url.as_str(), &image.bytes[..]))
            .collect();
        assert_eq!(
            images,
            [
                ("a.png", "https://example.test/dir/a.png", &b"PNG"[..]),
                ("/top.svg", "https://example.test/top.svg", &b"<svg/>"[..]),
            ]
        );
        let image_requests = requested
            .iter()
            .filter(|url| url.ends_with(".png") || url.ends_with(".svg"))
            .count();
        assert_eq!(image_requests, 3, "{requested:?}");
    }

    #[test]
    fn font_face_sources_resolve_against_their_stylesheet_and_fall_back() {
        let (result, requested) = load(
            &[
                (
                    "https://example.test/page.html",
                    r#"<link rel="stylesheet" href="css/site.css">
                       <style>@font-face { font-family: "B"; font-weight: bold;
                         src: local(B), url(missing.woff), url(x.eot) format("embedded-opentype"),
                              url(b.ttf) format("truetype") }</style>"#,
                ),
                (
                    "https://example.test/css/site.css",
                    "@font-face { font-family: A; font-style: italic;                      src: url(../f/a.woff2) format('woff2'), url(a.ttf) }",
                ),
                ("https://example.test/f/a.woff2", "wOF2"),
                ("https://example.test/b.ttf", "TTF"),
            ],
            "https://example.test/page.html",
        );
        let page = result.expect("page loads");
        let fonts: Vec<_> = page
            .resources
            .fonts
            .iter()
            .map(|font| {
                (
                    font.family.as_str(),
                    font.weight,
                    font.italic,
                    font.url.as_str(),
                )
            })
            .collect();
        assert_eq!(
            fonts,
            [
                ("A", (400, 400), true, "https://example.test/f/a.woff2"),
                ("B", (700, 700), false, "https://example.test/b.ttf"),
            ]
        );
        assert_eq!(&page.resources.fonts[1].bytes[..], b"TTF");
        assert!(requested.contains(&"https://example.test/missing.woff".to_owned()));
        assert!(
            !requested
                .iter()
                .any(|url| url.ends_with(".eot") || url.ends_with("a.ttf"))
        );
    }

    #[test]
    fn background_images_resolve_against_their_stylesheet_and_only_used_ones_load() {
        let (result, requested) = load(
            &[
                (
                    "https://example.test/dir/page.html",
                    r#"<link rel="stylesheet" href="/css/site.css">
                       <style>.logo { background: url(/images/nav_logo.png) 0 -261px repeat-x }
                              .unused { background-image: url(unused.png) }</style>
                       <div class="logo"></div><div class="icon"></div>
                       <p style="background-image: url('inline.png')"></p>
                       <img src="inline.png">"#,
                ),
                (
                    "https://example.test/css/site.css",
                    ".icon { background-image: url(icons/a.png), linear-gradient(red, blue) }",
                ),
                ("https://example.test/images/nav_logo.png", "LOGO"),
                ("https://example.test/css/icons/a.png", "ICON"),
                ("https://example.test/dir/inline.png", "INLINE"),
            ],
            "https://example.test/dir/page.html",
        );
        let page = result.expect("page loads");
        let images: Vec<_> = page
            .resources
            .images
            .iter()
            .map(|image| (image.src.as_str(), &image.bytes[..]))
            .collect();
        // Sheet URLs are made absolute in the sheet text, so layout keys
        // them by the absolute URL; `style` attributes and `<img src>` keep
        // their text and share one download.
        assert_eq!(
            images,
            [
                ("inline.png", &b"INLINE"[..]),
                ("https://example.test/images/nav_logo.png", &b"LOGO"[..]),
                ("https://example.test/css/icons/a.png", &b"ICON"[..]),
            ]
        );
        assert!(
            page.stylesheets
                .iter()
                .any(|sheet| sheet.contains("url(\"https://example.test/css/icons/a.png\")"))
        );
        assert!(!requested.iter().any(|url| url.contains("unused")));
        let inline_requests = requested
            .iter()
            .filter(|url| url.ends_with("inline.png"))
            .count();
        assert_eq!(inline_requests, 1, "{requested:?}");
    }

    #[test]
    fn remote_pages_may_not_load_local_images() {
        let (result, requested) = load(
            &[("https://example.test/", r#"<img src="file:///etc/x.png">"#)],
            "https://example.test/",
        );
        assert!(result.unwrap().resources.images.is_empty());
        assert_eq!(requested, ["https://example.test/"]);
    }

    #[test]
    fn timeline_covers_a_failed_document_download() {
        let (result, _, timeline) = load_timed(&[], "https://example.test/missing.html");
        assert!(result.is_err());
        assert_eq!(timeline.len(), 1);
        assert_eq!(timeline[0].label, "Download missing.html");
    }

    #[test]
    fn addresses_without_a_scheme_get_https() {
        assert_eq!(
            normalize_address("  example.com/a ").unwrap().as_str(),
            "https://example.com/a"
        );
        assert_eq!(
            normalize_address("http://example.com").unwrap().scheme(),
            "http"
        );
        assert_eq!(
            normalize_address("byui://welcome/page").unwrap().scheme(),
            "byui"
        );
        assert!(matches!(
            normalize_address("   "),
            Err(LoadError::InvalidUrl { .. })
        ));
        assert!(matches!(
            normalize_address("http://exa mple.com"),
            Err(LoadError::InvalidUrl { .. })
        ));
    }

    #[test]
    fn relative_links_resolve_against_the_document_url() {
        let (page, requested) = load(
            &[
                (
                    "https://example.com/ladder/l3/",
                    "<link rel=\"stylesheet\" href=\"style.css\">\
                     <link rel=stylesheet href=\"/abs.css\">\
                     <script src=\"../app.js\"></script>",
                ),
                ("https://example.com/ladder/l3/style.css", "a{}"),
                ("https://example.com/abs.css", "b{}"),
                ("https://example.com/ladder/app.js", "1+1"),
            ],
            "example.com/ladder/l3/",
        );
        let page = page.unwrap();

        assert_eq!(page.stylesheets, ["a{}", "b{}"]);
        assert_eq!(page.scripts, ["1+1"]);
        assert!(requested.contains(&"https://example.com/ladder/app.js".to_owned()));
    }

    #[test]
    fn stylesheets_keep_document_order_across_links_and_style_elements() {
        let (page, _) = load(
            &[
                (
                    "https://example.com/",
                    "<head><link rel=\"stylesheet\" href=\"1.css\">\
                     <style>two{}</style>\
                     <link rel=\"icon\" href=\"icon.png\">\
                     <link rel=\"stylesheet\" href=\"3.css\"></head>\
                     <body><script>inline()</script><script src=\"s.js\"></script></body>",
                ),
                ("https://example.com/1.css", "one{}"),
                ("https://example.com/3.css", "three{}"),
                ("https://example.com/s.js", "external()"),
            ],
            "https://example.com/",
        );
        let page = page.unwrap();

        assert_eq!(page.stylesheets, ["one{}", "two{}", "three{}"]);
        assert_eq!(page.scripts, ["inline()", "external()"]);
    }

    #[test]
    fn media_attributes_wrap_stylesheets_and_alternates_and_disabled_are_skipped() {
        let (page, requested) = load(
            &[
                (
                    "https://example.com/",
                    "<link rel=stylesheet href=print.css media=print>\
                     <link rel=stylesheet href=all.css media=ALL>\
                     <link rel=stylesheet href=blank.css media=\"  \">\
                     <link rel=\"alternate stylesheet\" href=alt.css>\
                     <link rel=stylesheet href=off.css disabled>\
                     <style media=\"(min-width: 600px)\">wide{}</style>\
                     <style disabled>off{}</style>\
                     <style media=\"screen; } x{\">bad{}</style>\
                     <style>plain{}</style>",
                ),
                ("https://example.com/print.css", "p{}"),
                ("https://example.com/all.css", "a{}"),
                ("https://example.com/blank.css", "b{}"),
                ("https://example.com/alt.css", "alt{}"),
                ("https://example.com/off.css", "off{}"),
            ],
            "https://example.com/",
        );
        let page = page.unwrap();

        assert_eq!(
            page.stylesheets,
            [
                "@media print {\np{}\n}",
                "a{}",
                "b{}",
                "@media (min-width: 600px) {\nwide{}\n}",
                "@media not all {\nbad{}\n}",
                "plain{}",
            ]
        );
        assert!(
            !requested
                .iter()
                .any(|url| url.ends_with("alt.css") || url.ends_with("off.css"))
        );
    }

    #[test]
    fn imports_inherit_the_importing_sheets_media_and_keep_fonts_loading() {
        let (page, _) = load(
            &[
                (
                    "https://example.com/",
                    "<link rel=stylesheet href=main.css media=print>",
                ),
                (
                    "https://example.com/main.css",
                    "@import \"base.css\"; @font-face { font-family: F; src: url(f.woff2) } m{}",
                ),
                ("https://example.com/base.css", "base{}"),
                ("https://example.com/f.woff2", "font"),
            ],
            "https://example.com/",
        );
        let page = page.unwrap();

        assert_eq!(page.stylesheets.len(), 2);
        assert!(
            page.stylesheets
                .iter()
                .all(|sheet| sheet.starts_with("@media print {"))
        );
        assert!(page.stylesheets[0].contains("base{}"));
        assert_eq!(page.resources.fonts.len(), 1);
        let sheet = css::parse_stylesheet(&page.stylesheets[1]);
        assert_eq!(sheet.at_rules.len(), 1);
        assert_eq!(sheet.at_rules[0].name, "media");
        assert_eq!(sheet.at_rules[0].prelude.trim(), "print");
    }

    #[test]
    fn a_failing_subresource_is_skipped_without_failing_the_page() {
        let (page, requested) = load(
            &[
                (
                    "https://example.com/",
                    "<link rel=\"stylesheet\" href=\"missing.css\">\
                     <link rel=\"stylesheet\" href=\"ok.css\">\
                     <script src=\"missing.js\"></script><script>kept()</script>",
                ),
                ("https://example.com/ok.css", "ok{}"),
            ],
            "https://example.com/",
        );
        let page = page.unwrap();

        assert_eq!(page.stylesheets, ["ok{}"]);
        // The failed script leaves an empty slot so indices match elements.
        assert_eq!(page.scripts, ["", "kept()"]);
        assert!(requested.contains(&"https://example.com/missing.css".to_owned()));
        // Each sheet stays tied to its element, failures included.
        let elements = page.resources.stylesheet_elements.unwrap();
        let summary: Vec<_> = elements
            .iter()
            .map(|sheet| (sheet.href.as_deref(), sheet.sources.as_deref()))
            .collect();
        assert_eq!(
            summary,
            [
                (Some("missing.css"), None),
                (Some("ok.css"), Some(&["ok{}".to_owned()][..])),
            ]
        );
        let tree = html::parse_raw_html(&page.html);
        assert!(matches!(
            tree.get_node(html::NodeID::new(elements[1].node))
                .map(html::Node::get_kind),
            Some(html::NodeKind::Element(element)) if element.get_name() == "link"
        ));
    }

    #[test]
    fn remote_pages_may_not_load_local_scheme_subresources() {
        let (page, requested) = load(
            &[(
                "https://example.com/",
                "<link rel=\"stylesheet\" href=\"byui://welcome/style.css\">\
                 <script src=\"file:///etc/passwd\"></script>",
            )],
            "https://example.com/",
        );
        let page = page.unwrap();

        assert!(page.stylesheets.is_empty());
        assert_eq!(page.scripts, [""]);
        assert_eq!(requested, ["https://example.com/"]);
    }

    #[test]
    fn main_document_failure_is_a_load_error_and_renders_an_error_page() {
        let (result, _) = load(&[], "https://example.com/gone");
        let error = result.unwrap_err();
        assert!(matches!(error, LoadError::Status { status: 404, .. }));

        let page = error_page("https://example.com/<b>", &error);
        assert!(page.html.contains("https://example.com/&lt;b&gt;"));
        assert!(page.html.contains("404"));
        assert!(!page.html.contains("<b>"));
    }

    #[test]
    fn error_design_escapes_diagnostics_and_keeps_an_isolated_document() {
        let error = LoadError::InvalidUrl {
            address: "<script>&bad".into(),
            reason: "<img src=x> \"invalid\"".into(),
        };
        let page = error_page("https://example.test/<b>?a=1&b=2", &error);
        assert!(page.html.contains("<h1>This page can't be reached</h1>"));
        assert!(page.html.contains("Check the website address"));
        assert!(page.html.contains("&lt;b&gt;?a=1&amp;b=2"));
        assert!(page.html.contains("&lt;img src=x&gt; &quot;invalid&quot;"));
        assert!(!page.html.contains("<script>"));
        assert!(page.url.is_empty());
        assert!(page.scripts.is_empty());
        assert_eq!(page.stylesheets, [error_page_stylesheet(false)]);
        assert_ne!(error_page_stylesheet(false), error_page_stylesheet(true));
        assert!(error_page_stylesheet(true).contains("#24252a"));
        assert!(error_page_stylesheet(false).contains("max-width: 560px"));
    }

    #[test]
    fn error_messages_describe_status_and_request_failures() {
        let status = error_page(
            "https://example.test/",
            &LoadError::Status {
                status: 503,
                status_text: "Unavailable".into(),
            },
        );
        assert!(status.html.contains("The website returned an error"));
        assert!(status.html.contains("503"));
        let request = error_page(
            "https://example.test/",
            &LoadError::Request(net::RequestError::NetworkError),
        );
        assert!(
            request
                .html
                .contains("Check the address or your internet connection")
        );
    }

    #[test]
    fn page_url_is_the_final_document_url() {
        let (page, _) = load(&[("https://example.com/a/", "<p>hi</p>")], "example.com/a/");
        assert_eq!(page.unwrap().url, "https://example.com/a/");
    }

    #[test]
    fn different_https_origins_get_different_contexts() {
        let a = security_context_for_url("https://a.example/x");
        let b = security_context_for_url("https://b.example/x");
        assert_ne!(a.storage_key(), b.storage_key());
        assert_eq!(a, security_context_for_url("https://a.example/y?q#f"));
        assert_ne!(a, security_context_for_url("http://a.example/x"));
        assert_ne!(a, security_context_for_url("https://a.example:8443/x"));
    }

    #[test]
    fn welcome_keeps_its_context_and_remote_pages_do_not_get_it() {
        let welcome = RendererSecurityContext::new(
            Origin::new("byui", "welcome", None),
            StoragePermission::Allowed,
        );
        assert_eq!(security_context_for_url("byui://welcome/page"), welcome);
        assert_ne!(security_context_for_url("https://welcome/"), welcome);
        assert_ne!(security_context_for_url("https://example.com/"), welcome);
    }

    #[test]
    fn unsupported_origins_are_isolated_without_storage() {
        for url in [
            "",
            "not a url",
            "file:///etc/passwd",
            "data:text/html,hi",
            "https:///",
        ] {
            let context = security_context_for_url(url);
            assert!(!context.can_read_storage() && !context.can_write_storage());
            assert!(context.origin().is_opaque());
        }
    }

    #[test]
    fn normal_documents_get_storage_by_default() {
        let policy = PermissionPolicy::new();

        for url in [
            "http://example.com/",
            "https://example.com/",
            "byui://welcome/page",
        ] {
            let context = security_context_for_url_with_policy(url, &policy);
            assert!(context.can_read_storage());
            assert!(context.can_write_storage());
        }
    }

    #[test]
    fn explicit_storage_denial_is_applied_to_the_renderer_context() {
        let origin = Origin::new("https", "example.com", None);
        let mut policy = PermissionPolicy::new();
        policy.deny(origin, PermissionKind::Storage);

        let context = security_context_for_url_with_policy("https://example.com/page", &policy);

        assert!(!context.can_read_storage());
        assert!(!context.can_write_storage());
    }

    #[test]
    fn policy_grants_reach_the_renderer_context_without_changing_defaults() {
        let origin = Origin::new("https", "example.com", None);
        let mut policy = PermissionPolicy::new();
        policy.grant(origin, PermissionKind::Cookies);

        let context = security_context_for_url_with_policy("https://example.com/page", &policy);

        assert!(context.can_read_storage());
        assert!(context.has_permission(PermissionKind::Cookies));
        assert!(!context.has_permission(PermissionKind::Geolocation));
    }

    #[test]
    fn unsafe_documents_remain_denied_even_when_policy_grants_storage() {
        let opaque = Origin::opaque();
        let mut policy = PermissionPolicy::new();
        policy.grant(opaque, PermissionKind::Storage);

        let context = security_context_for_url_with_policy("data:text/html,hello", &policy);

        assert_eq!(context.origin().scheme(), "opaque");
        assert!(!context.can_read_storage());
        assert!(!context.can_write_storage());
    }

    #[test]
    fn load_page_reads_the_embedded_welcome_page_through_the_controller() {
        let controller = request_controller(None);
        let page = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(load_page(&controller, "byui://welcome/page"))
            .expect("welcome page should load");
        assert!(page.stylesheets[0].contains("background-color"));
        assert!(page.scripts[0].contains("showOak("));
    }

    #[test]
    fn unknown_byui_routes_report_a_request_error() {
        let controller = request_controller(None);
        let result = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(load_page(&controller, "byui://missing/page"));
        assert!(matches!(result, Err(LoadError::Request(_))));
    }
}
