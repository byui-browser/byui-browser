//! Style sheet links and images of a live page: fetching what scripts add
//! and firing `load`/`error` at the elements.
//!
//! A [`SubresourceLoader`] watches the page's document between tasks
//! ([`SubresourceLoader::reconcile`]):
//!
//! - A connected `<link rel="stylesheet" href>` whose resolved URL it has
//!   not requested yet (inserted by a script, or given a new `href`, or
//!   re-enabled) is fetched on a background thread through the page's
//!   [`net::RequestController`], with the document-policy checks the page
//!   loader applies, its `@import`s followed and its `url()`s made absolute.
//!   When the download finishes, the page's event loop attaches the sheet to
//!   the link ([`webapis::Document::set_owned_style_sheet`]), which restyles
//!   the page, then fires `load` at the link. A blocked or failed download
//!   fires `error` and detaches the link's old sheet.
//! - An `<img>` whose `src` changed (connected or not, like `new Image()`)
//!   fires `load` once its image is available: images the page loader
//!   already downloaded are reused, others are fetched. A failed or blocked
//!   image fires `error`.
//!
//! Links and images present when the page opens were fetched by the page
//! loader; [`SubresourceLoader::new`] queues their `load`/`error` events in
//! document order so the page session fires them before the window `load`
//! event.
//!
//! # Limitations
//!
//! - Images fetched at runtime only drive events: the renderer still paints
//!   the images the page loader downloaded.
//! - Web fonts and background images named by sheets fetched at runtime are
//!   not downloaded.
//! - Elements are noticed at the end of the task that changed them, not
//!   during the DOM call.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use html::{NodeID, NodeKind};
use js::Object;
use net::{RequestController, RequestDestination, Url};
use webapis::{Document, DocumentLifecycle, OwnedStyleSheet};

use crate::{ElementStylesheet, ImageResource};

/// What a pending entry is waiting for.
enum PendingKind {
    /// A style sheet requested from this URL.
    Sheet(String),
    /// An image for this `src`.
    Image(String),
}

/// One fetch whose element event has not fired yet.
struct Pending {
    node: NodeID,
    kind: PendingKind,
    /// `None` while downloading; then the loaded sheet (`None` for images)
    /// or a failure diagnostic.
    result: Option<Result<Option<OwnedStyleSheet>, String>>,
}

#[derive(Default)]
struct State {
    /// The resolved URL each link last requested.
    links: HashMap<NodeID, String>,
    /// The `src` each image last loaded.
    images: HashMap<NodeID, String>,
    next_ticket: u64,
    /// Pending fetches by ticket; events fire in ticket order.
    pending: BTreeMap<u64, Pending>,
}

struct Shared {
    state: Mutex<State>,
    document: Weak<Mutex<Document>>,
    lifecycle: DocumentLifecycle,
    window: Object,
    controller: Arc<RequestController>,
    document_url: Url,
    policy: net::DocumentPolicy,
    /// Images the page loader downloaded, by `src` as written.
    page_images: Arc<[ImageResource]>,
}

/// Fetches style sheet links and images scripts change, and fires their
/// element events. See the module documentation.
pub(crate) struct SubresourceLoader {
    shared: Arc<Shared>,
}

/// Services and load results a [`SubresourceLoader`] needs from its page.
pub(crate) struct SubresourceLoaderParts<'a> {
    pub(crate) document: Arc<Mutex<Document>>,
    pub(crate) lifecycle: DocumentLifecycle,
    pub(crate) window: Object,
    pub(crate) controller: Arc<RequestController>,
    pub(crate) document_url: Url,
    pub(crate) policy: net::DocumentPolicy,
    /// The page loader's style sheets, already attached to their elements.
    pub(crate) stylesheets: &'a [(NodeID, &'a ElementStylesheet)],
    pub(crate) page_images: Arc<[ImageResource]>,
}

impl SubresourceLoader {
    /// Creates a loader for a page whose parser-inserted links and images
    /// the page loader already fetched, and queues their `load`/`error`
    /// events in document order.
    pub(crate) fn new(parts: SubresourceLoaderParts<'_>) -> Self {
        let loader = Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State::default()),
                document: Arc::downgrade(&parts.document),
                lifecycle: parts.lifecycle,
                window: parts.window,
                controller: parts.controller,
                document_url: parts.document_url,
                policy: parts.policy,
                page_images: parts.page_images,
            }),
        };
        let mut state = loader.lock();
        let loaded: HashMap<NodeID, &ElementStylesheet> =
            parts.stylesheets.iter().copied().collect();
        // The initial document's links and images in tree order.
        let (links, images) = {
            let document = parts
                .document
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            (document.stylesheet_links(), image_sources(&document))
        };
        let mut events: Vec<(NodeID, Pending)> = Vec::new();
        for (node, href) in links {
            let url = loader.resolve(&href).map(|url| url.to_string());
            let result = match (loaded.get(&node), &url) {
                (Some(sheet), Ok(_)) if sheet.sources.is_some() => Ok(None),
                (_, Err(reason)) => Err(reason.clone()),
                _ => Err(format!("{href}: the style sheet did not load")),
            };
            let url = url.unwrap_or(href);
            state.links.insert(node, url.clone());
            events.push((
                node,
                Pending {
                    node,
                    kind: PendingKind::Sheet(url),
                    result: Some(result),
                },
            ));
        }
        for (node, src) in images {
            let result = if loader.page_image(&src) {
                Ok(None)
            } else {
                Err(format!("{src}: the image did not load"))
            };
            state.images.insert(node, src.clone());
            events.push((
                node,
                Pending {
                    node,
                    kind: PendingKind::Image(src),
                    result: Some(result),
                },
            ));
        }
        events.sort_by_key(|(node, _)| tree_position(&parts.document, *node));
        for (_, pending) in events {
            let ticket = state.next_ticket;
            state.next_ticket += 1;
            state.pending.insert(ticket, pending);
        }
        drop(state);
        loader
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn resolve(&self, reference: &str) -> Result<Url, String> {
        crate::load::subresource_url(&self.shared.document_url, reference.trim())
    }

    fn page_image(&self, src: &str) -> bool {
        self.shared.page_images.iter().any(|image| image.src == src)
    }

    /// Whether a fetch is still downloading.
    pub(crate) fn in_flight(&self) -> bool {
        self.lock()
            .pending
            .values()
            .any(|pending| pending.result.is_none())
    }

    /// Whether an element event is ready to fire.
    pub(crate) fn has_ready(&self) -> bool {
        self.lock()
            .pending
            .values()
            .any(|pending| pending.result.is_some())
    }

    /// Starts fetches for links and images that changed since the last
    /// call. Call between tasks; it does not run scripts.
    pub(crate) fn reconcile(&self) {
        let Some(document) = self.shared.document.upgrade() else {
            return;
        };
        let (links, images) = {
            let document = document.lock().unwrap_or_else(PoisonError::into_inner);
            (document.stylesheet_links(), image_sources(&document))
        };
        let mut starts = Vec::new();
        {
            let mut state = self.lock();
            // A link that stopped naming a sheet is requested again when
            // it names one later.
            state
                .links
                .retain(|node, _| links.iter().any(|(linked, _)| linked == node));
            for (node, href) in links {
                let url = self.resolve(&href);
                let key = url
                    .as_ref()
                    .map_or_else(|_| href.clone(), |url| url.to_string());
                if state.links.get(&node) == Some(&key) {
                    continue;
                }
                state.links.insert(node, key.clone());
                let ticket = state.next_ticket;
                state.next_ticket += 1;
                let url = url.and_then(|url| {
                    if crate::scripts::subresource_allowed(
                        &self.shared.document_url,
                        &self.shared.policy,
                        &url,
                        RequestDestination::Style,
                    ) {
                        Ok(url)
                    } else {
                        Err(format!("{url} is blocked by the document policy"))
                    }
                });
                state.pending.insert(
                    ticket,
                    Pending {
                        node,
                        kind: PendingKind::Sheet(key),
                        result: url.as_ref().err().map(|reason| Err(reason.clone())),
                    },
                );
                if let Ok(url) = url {
                    starts.push((ticket, url, true));
                }
            }
            for (node, src) in images {
                if state.images.get(&node) == Some(&src) {
                    continue;
                }
                state.images.insert(node, src.clone());
                let ticket = state.next_ticket;
                state.next_ticket += 1;
                let reused = self.page_image(&src);
                let url = if reused {
                    None
                } else {
                    Some(self.resolve(&src).and_then(|url| {
                        if crate::scripts::subresource_allowed(
                            &self.shared.document_url,
                            &self.shared.policy,
                            &url,
                            RequestDestination::Image,
                        ) {
                            Ok(url)
                        } else {
                            Err(format!("{url} is blocked by the document policy"))
                        }
                    }))
                };
                let result = match &url {
                    None => Some(Ok(None)),
                    Some(Err(reason)) => Some(Err(reason.clone())),
                    Some(Ok(_)) => None,
                };
                state.pending.insert(
                    ticket,
                    Pending {
                        node,
                        kind: PendingKind::Image(src),
                        result,
                    },
                );
                if let Some(Ok(url)) = url {
                    starts.push((ticket, url, false));
                }
            }
        }
        for (ticket, url, is_sheet) in starts {
            self.start_fetch(ticket, url, is_sheet);
        }
    }

    /// Downloads `url` on a background thread and records the result
    /// under `ticket`.
    fn start_fetch(&self, ticket: u64, url: Url, is_sheet: bool) {
        log::debug!(
            "fetching {} {url}",
            if is_sheet { "style sheet" } else { "image" }
        );
        let weak = Arc::downgrade(&self.shared);
        let controller = Arc::clone(&self.shared.controller);
        let document_url = self.shared.document_url.clone();
        let policy = self.shared.policy.clone();
        let spawned = std::thread::Builder::new()
            .name("subresource-fetch".into())
            .spawn(move || {
                let result = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) if is_sheet => runtime
                        .block_on(crate::load::fetch_stylesheet(
                            &controller,
                            url.clone(),
                            &document_url,
                            policy,
                        ))
                        .map(|(final_url, sources)| {
                            Some(OwnedStyleSheet {
                                url: final_url.to_string(),
                                sources,
                            })
                        })
                        .map_err(|error| format!("{url}: {error}")),
                    Ok(runtime) => runtime
                        .block_on(crate::load::fetch_image(
                            &controller,
                            url.clone(),
                            &document_url,
                            policy,
                        ))
                        .map(|_| None)
                        .map_err(|error| format!("{url}: {error}")),
                    Err(error) => Err(format!("could not start the network runtime: {error}")),
                };
                complete(&weak, ticket, result);
            });
        if let Err(error) = spawned {
            complete(
                &Arc::downgrade(&self.shared),
                ticket,
                Err(format!("could not start the download: {error}")),
            );
        }
    }

    /// Attaches every downloaded sheet and fires the element events that
    /// are ready, oldest first, each followed by a microtask checkpoint.
    /// Returns the number of events fired.
    pub(crate) fn run_ready(&self) -> usize {
        let mut handled = 0;
        loop {
            let next = {
                let mut state = self.lock();
                let ticket = state
                    .pending
                    .iter()
                    .find(|(_, pending)| pending.result.is_some())
                    .map(|(ticket, _)| *ticket);
                ticket.and_then(|ticket| state.pending.remove(&ticket))
            };
            let Some(pending) = next else {
                break;
            };
            if self.fire(pending) {
                handled += 1;
            }
        }
        handled
    }

    /// Applies one finished fetch and fires its event. Returns whether an
    /// event fired.
    fn fire(&self, pending: Pending) -> bool {
        let Some(document) = self.shared.document.upgrade() else {
            return false;
        };
        let Some(result) = pending.result else {
            return false;
        };
        // A link or image changed again since this fetch started; the newer
        // request fires its own event.
        {
            let state = self.lock();
            let current = match &pending.kind {
                PendingKind::Sheet(url) => state.links.get(&pending.node) == Some(url),
                PendingKind::Image(src) => state.images.get(&pending.node) == Some(src),
            };
            if !current {
                return false;
            }
        }
        let event = match (&pending.kind, result) {
            (PendingKind::Sheet(_), Ok(sheet)) => {
                if let Some(sheet) = sheet {
                    document
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .set_owned_style_sheet(pending.node, sheet);
                }
                "load"
            }
            (PendingKind::Sheet(_), Err(reason)) => {
                log::warn!("style sheet did not load: {reason}");
                document
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove_owned_style_sheet(pending.node);
                "error"
            }
            (PendingKind::Image(_), Ok(_)) => "load",
            (PendingKind::Image(_), Err(reason)) => {
                log::debug!("image did not load: {reason}");
                "error"
            }
        };
        let lifecycle = &self.shared.lifecycle;
        match lifecycle.element_object(pending.node) {
            Ok(Some(element)) => {
                if let Err(error) = lifecycle.dispatch_element_event(&element, pending.node, event)
                {
                    log::warn!("element {event} event failed: {error}");
                }
            }
            Ok(None) => return false,
            Err(error) => {
                log::warn!("could not wrap element for its {event} event: {error}");
                return false;
            }
        }
        if let Err(error) = webapis::run_window_microtasks(&self.shared.window) {
            log::warn!("microtask checkpoint failed: {error}");
        }
        true
    }
}

fn complete(shared: &Weak<Shared>, ticket: u64, result: Result<Option<OwnedStyleSheet>, String>) {
    let Some(shared) = shared.upgrade() else {
        return;
    };
    if let Some(pending) = shared
        .state
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .pending
        .get_mut(&ticket)
    {
        pending.result = Some(result);
    }
}

/// Every HTML `<img>` element with a non-empty `src`, connected or not,
/// with its trimmed `src`, in node order.
fn image_sources(document: &Document) -> Vec<(NodeID, String)> {
    let Some(source) = document.html_document() else {
        return Vec::new();
    };
    source
        .get_nodes()
        .iter()
        .enumerate()
        .filter_map(|(index, node)| match node.get_kind() {
            NodeKind::Element(element)
                if element.get_name() == "img"
                    && *element.get_namespace() == html::Namespace::Html =>
            {
                let src = element
                    .get_attributes()
                    .iter()
                    .find(|attribute| attribute.get_name() == "src")
                    .map(|attribute| attribute.get_value().trim().to_owned())?;
                (!src.is_empty()).then_some((NodeID::new(index), src))
            }
            _ => None,
        })
        .collect()
}

/// `node`'s position in a tree-order walk of the document, so initial
/// events fire in document order; detached nodes sort last.
fn tree_position(document: &Arc<Mutex<Document>>, node: NodeID) -> usize {
    let document = document.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(source) = document.html_document() else {
        return usize::MAX;
    };
    let mut stack = vec![*source.get_root()];
    let mut position = 0;
    while let Some(current) = stack.pop() {
        if current == node {
            return position;
        }
        position += 1;
        if let Some(data) = source.get_node(current) {
            stack.extend(data.get_children().iter().rev().copied());
        }
    }
    usize::MAX
}
