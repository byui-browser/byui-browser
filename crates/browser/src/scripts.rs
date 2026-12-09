//! Script element processing for one page: parser-inserted script ordering
//! (`async`/`defer`), and `<script>` elements that page scripts insert.
//!
//! A [`ScriptLoader`] is installed as the document's
//! [`webapis::ScriptInsertionHook`]. When a page script connects a script
//! element:
//!
//! - an inline script (no `src`) runs synchronously, before the inserting
//!   call returns, with `document.currentScript` set to the element;
//! - an external script is fetched on a background thread through the page's
//!   [`net::RequestController`], with the same URL and document-policy checks
//!   as parser-inserted scripts. When the download finishes, the page's event
//!   loop runs it as its own task ([`ScriptLoader::run_ready`]), then fires
//!   `load` at the element. A blocked or failed download fires `error`
//!   instead.
//!
//! Dynamically inserted external scripts run in the order their downloads
//! finish, like `async` scripts, unless the page set `script.async = false`;
//! those run in insertion order relative to each other.
//!
//! # Limitations
//!
//! - Module scripts (`type="module"`) and import maps are not supported and
//!   are skipped with a log message. Data blocks (other `type` values) never
//!   run.
//! - The "already started" flag is tracked by node. Scripts parsed from markup
//!   (the initial document and `innerHTML`) are marked started at the end of
//!   each task, so they never run when moved later. A script element created
//!   with `createElement` that is connected only as a descendant of a node
//!   inserted with `append()`, `prepend()`, `before()`, `after()`, or
//!   `replaceWith()` is not reported by the DOM layer, so it does not run.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::time::Instant;

use html::{NodeID, NodeKind};
use js::{Object, ScriptEvaluator, Value};
use net::{RequestController, RequestDestination, Url};
use webapis::{Document, DocumentLifecycle, ScriptInsertionHook};

/// Whether a `<script>` element's `type` and `language` attributes make it a
/// classic script this browser runs.
pub(crate) enum ScriptKind {
    /// A classic script.
    Classic,
    /// A module script, which this browser does not run yet.
    Module,
    /// A data block or unknown type that never runs.
    Data,
}

/// Classifies a script element from its `type` and `language` attributes,
/// following HTML's "prepare the script element" type rules.
pub(crate) fn script_kind(type_attribute: Option<&str>, language: Option<&str>) -> ScriptKind {
    const JAVASCRIPT_TYPES: [&str; 16] = [
        "application/ecmascript",
        "application/javascript",
        "application/x-ecmascript",
        "application/x-javascript",
        "text/ecmascript",
        "text/javascript",
        "text/javascript1.0",
        "text/javascript1.1",
        "text/javascript1.2",
        "text/javascript1.3",
        "text/javascript1.4",
        "text/javascript1.5",
        "text/jscript",
        "text/livescript",
        "text/x-ecmascript",
        "text/x-javascript",
    ];
    let type_string = match (type_attribute, language) {
        (Some(value), _) if !value.is_empty() => value.trim().to_ascii_lowercase(),
        (Some(_), _) | (None, None) => return ScriptKind::Classic,
        (None, Some("")) => return ScriptKind::Classic,
        (None, Some(language)) => format!("text/{}", language.trim().to_ascii_lowercase()),
    };
    let essence = type_string
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned();
    if JAVASCRIPT_TYPES.contains(&essence.as_str()) {
        ScriptKind::Classic
    } else if essence == "module" {
        ScriptKind::Module
    } else {
        ScriptKind::Data
    }
}

/// Whether the document `policy` permits a classic script fetched from
/// `url` for the document at `document_url`, for an element whose `nonce`
/// is `nonce`.
pub(crate) fn script_url_allowed(
    document_url: &Url,
    policy: &net::DocumentPolicy,
    url: &Url,
    nonce: Option<&str>,
) -> bool {
    let mut request = policy_request(document_url, policy, url, RequestDestination::Script);
    request.set_cryptographic_nonce(nonce.map(str::to_owned));
    crate::document_policy::check_request(&request).is_ok()
}

/// Whether the document `policy` permits fetching `url` with request
/// `destination` (such as a style sheet or image) for the document at
/// `document_url`.
pub(crate) fn subresource_allowed(
    document_url: &Url,
    policy: &net::DocumentPolicy,
    url: &Url,
    destination: RequestDestination,
) -> bool {
    crate::document_policy::check_request(&policy_request(document_url, policy, url, destination))
        .is_ok()
}

/// A request for `url` from the document at `document_url` under `policy`,
/// for checking with [`crate::document_policy::check_request`].
fn policy_request(
    document_url: &Url,
    policy: &net::DocumentPolicy,
    url: &Url,
    destination: RequestDestination,
) -> net::Request {
    let mut request = net::Request::get(url.as_str());
    request.set_destination(destination);
    let mut environment =
        net::FetchEnvironment::from_url(document_url.clone()).unwrap_or_else(|_| {
            net::FetchEnvironment {
                base_url: Some(document_url.clone()),
                ..net::FetchEnvironment::default()
            }
        });
    environment.document_policy = Some(policy.clone());
    request.set_environment(environment);
    request
}

/// One inserted external script waiting to download or to run.
struct PendingScript {
    element: Object,
    node: NodeID,
    /// `true` when the page set `async = false`, so the script runs in
    /// insertion order relative to other such scripts.
    ordered: bool,
    /// The script's URL, which names it in runtime error locations.
    url: Option<String>,
    /// `None` while downloading; then the source or a failure diagnostic.
    result: Option<Result<String, String>>,
}

#[derive(Default)]
struct LoaderState {
    /// Script nodes whose "already started" flag is set.
    started: HashSet<NodeID>,
    next_ticket: u64,
    pending: HashMap<u64, PendingScript>,
}

struct LoaderShared {
    state: Mutex<LoaderState>,
    /// Signalled whenever a download finishes.
    completed: Condvar,
    document: Weak<Mutex<Document>>,
    evaluator: ScriptEvaluator,
    lifecycle: DocumentLifecycle,
    window: Object,
    controller: Arc<RequestController>,
    document_url: Url,
    policy: net::DocumentPolicy,
}

/// Runs script elements for one page session. See the module documentation.
pub(crate) struct ScriptLoader {
    shared: Arc<LoaderShared>,
}

/// Services a [`ScriptLoader`] needs from its page.
pub(crate) struct ScriptLoaderParts {
    pub(crate) document: Arc<Mutex<Document>>,
    pub(crate) evaluator: ScriptEvaluator,
    pub(crate) lifecycle: DocumentLifecycle,
    pub(crate) window: Object,
    pub(crate) controller: Arc<RequestController>,
    pub(crate) document_url: Url,
    pub(crate) policy: net::DocumentPolicy,
}

impl ScriptLoader {
    /// Creates a loader and marks every script already in the document as
    /// started, since the parser runs those.
    pub(crate) fn new(parts: ScriptLoaderParts) -> Self {
        let loader = Self {
            shared: Arc::new(LoaderShared {
                state: Mutex::new(LoaderState::default()),
                completed: Condvar::new(),
                document: Arc::downgrade(&parts.document),
                evaluator: parts.evaluator,
                lifecycle: parts.lifecycle,
                window: parts.window,
                controller: parts.controller,
                document_url: parts.document_url,
                policy: parts.policy,
            }),
        };
        loader.mark_markup_scripts_started();
        loader
    }

    /// Installs this loader as the document's script insertion hook. The
    /// hook holds the loader weakly, so it stops once the session is dropped.
    pub(crate) fn install(&self, document: &Arc<Mutex<Document>>) {
        let shared = Arc::downgrade(&self.shared);
        document
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .set_script_insertion_hook(ScriptInsertionHook(Arc::new(move |element, node| {
                if let Some(shared) = shared.upgrade() {
                    script_inserted(&shared, element, node);
                }
            })));
    }

    /// The document lifecycle handle scripts run with.
    pub(crate) fn lifecycle(&self) -> &DocumentLifecycle {
        &self.shared.lifecycle
    }

    /// Sets the "already started" flag on every script element currently in
    /// the document tree. Run at the end of each task so scripts created by
    /// markup parsing (`innerHTML`) never run, even when moved later.
    pub(crate) fn mark_markup_scripts_started(&self) {
        let Some(document) = self.shared.document.upgrade() else {
            return;
        };
        let scripts: Vec<NodeID> = {
            let document = document.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(source) = document.html_document() else {
                return;
            };
            let root = *source.get_root();
            let connected = |mut node: NodeID| {
                while let Some(parent) = source.get_node(node).and_then(|data| data.get_parent()) {
                    if parent == root {
                        return true;
                    }
                    node = parent;
                }
                false
            };
            // Detached scripts from `createElement` must stay unstarted so a
            // later insertion still runs them.
            source
                .get_nodes()
                .iter()
                .enumerate()
                .filter(|(_, node)| {
                    matches!(node.get_kind(), NodeKind::Element(element)
                        if element.get_name() == "script")
                })
                .map(|(index, _)| NodeID::new(index))
                .filter(|node| connected(*node))
                .collect()
        };
        self.shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .started
            .extend(scripts);
    }

    /// Whether an inserted external script is still downloading.
    pub(crate) fn in_flight(&self) -> bool {
        self.shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pending
            .values()
            .any(|script| script.result.is_none())
    }

    /// Whether a downloaded script can run now.
    pub(crate) fn has_ready(&self) -> bool {
        let state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        next_ready(&state).is_some()
    }

    /// Blocks until a download finishes or `deadline` passes.
    pub(crate) fn wait_for_download(&self, deadline: Instant) {
        let state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if next_ready(&state).is_some() || !state.pending.values().any(|s| s.result.is_none()) {
            return;
        }
        let timeout = deadline.saturating_duration_since(Instant::now());
        let _ = self
            .shared
            .completed
            .wait_timeout(state, timeout)
            .unwrap_or_else(PoisonError::into_inner);
    }

    /// Runs every downloaded script that may run now, each as its own task
    /// followed by a microtask checkpoint and its `load` (or `error`) event.
    /// Returns the number of scripts handled.
    pub(crate) fn run_ready(&self) -> usize {
        let mut handled = 0;
        loop {
            let script = {
                let mut state = self
                    .shared
                    .state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let Some(ticket) = next_ready(&state) else {
                    break;
                };
                state.pending.remove(&ticket)
            };
            let Some(script) = script else {
                break;
            };
            handled += 1;
            let lifecycle = &self.shared.lifecycle;
            match script.result {
                Some(Ok(source)) => {
                    let previous = lifecycle.set_current_script(Some(script.element.clone()));
                    let result = self
                        .shared
                        .evaluator
                        .evaluate_named_script(&source, script.url.as_deref());
                    lifecycle.set_current_script(previous);
                    if let Err(error) = result {
                        log::warn!("inserted script failed: {}", error.describe());
                        let _ = webapis::report_window_error(
                            &self.shared.window,
                            &error,
                            self.shared.document_url.as_str(),
                        );
                    }
                    self.checkpoint();
                    if let Err(error) =
                        lifecycle.dispatch_element_event(&script.element, script.node, "load")
                    {
                        log::warn!("script load event failed: {error}");
                    }
                }
                Some(Err(reason)) => {
                    log::warn!("inserted script did not load: {reason}");
                    if let Err(error) =
                        lifecycle.dispatch_element_event(&script.element, script.node, "error")
                    {
                        log::warn!("script error event failed: {error}");
                    }
                }
                None => {}
            }
            self.checkpoint();
        }
        if handled > 0 {
            self.mark_markup_scripts_started();
        }
        handled
    }

    fn checkpoint(&self) {
        if let Err(error) = webapis::run_window_microtasks(&self.shared.window) {
            log::warn!("microtask checkpoint failed: {error}");
        }
        if let Err(error) = webapis::run_window_hashchange_events(&self.shared.window) {
            log::warn!("hashchange checkpoint failed: {error}");
        }
    }
}

/// The ticket of the next downloaded script allowed to run: the oldest
/// finished unordered script, else the oldest ordered script if it finished.
fn next_ready(state: &LoaderState) -> Option<u64> {
    let unordered = state
        .pending
        .iter()
        .filter(|(_, script)| !script.ordered && script.result.is_some())
        .map(|(ticket, _)| *ticket)
        .min();
    if unordered.is_some() {
        return unordered;
    }
    state
        .pending
        .iter()
        .filter(|(_, script)| script.ordered)
        .min_by_key(|(ticket, _)| **ticket)
        .filter(|(_, script)| script.result.is_some())
        .map(|(ticket, _)| *ticket)
}

/// Prepares a script element a page script just connected to the document.
fn script_inserted(shared: &Arc<LoaderShared>, element: &Object, node: NodeID) {
    if !shared
        .state
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .started
        .insert(node)
    {
        return;
    }
    let Some(document) = shared.document.upgrade() else {
        return;
    };
    let (attributes, text) = {
        let document = document.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(source) = document.html_document() else {
            return;
        };
        let attributes = match source.get_node(node).map(|data| data.get_kind()) {
            Some(NodeKind::Element(data)) => data
                .get_attributes()
                .iter()
                .map(|attribute| (attribute.get_name().clone(), attribute.get_value().clone()))
                .collect::<Vec<_>>(),
            _ => return,
        };
        (attributes, source.text_content(node).unwrap_or_default())
    };
    let attribute = |name: &str| {
        attributes
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    };
    // Script properties take precedence: `script.src = ...` without an
    // attribute reflection still names the script to load.
    let property = |name: &str| match element.get(name) {
        Some(Value::String(value)) => Some(value),
        _ => None,
    };
    let type_property = property("type");
    let type_attribute = type_property.as_deref().or(attribute("type"));
    match script_kind(type_attribute, attribute("language")) {
        ScriptKind::Classic => {}
        ScriptKind::Module => {
            log::info!("module scripts are not supported; skipping inserted script");
            return;
        }
        ScriptKind::Data => return,
    }
    let src = property("src").or_else(|| attribute("src").map(str::to_owned));
    // The `nonce` IDL attribute, or the content attribute it reflects.
    let nonce = property("nonce")
        .filter(|nonce| !nonce.is_empty())
        .or_else(|| attribute("nonce").map(str::to_owned));
    match src {
        Some(src) => {
            let ordered = matches!(element.get("async"), Some(Value::Boolean(false)))
                && attribute("async").is_none();
            fetch_inserted_script(shared, element, node, &src, ordered, nonce);
        }
        None => {
            if !crate::document_policy::allows_inline_script(&shared.policy, nonce.as_deref()) {
                log::debug!("inserted inline script blocked by document policy");
                return;
            }
            let source = property("text").unwrap_or(text);
            let lifecycle = &shared.lifecycle;
            let previous = lifecycle.set_current_script(Some(element.clone()));
            let name = format!("{} (inserted inline script)", shared.document_url);
            let result = shared
                .evaluator
                .evaluate_named_script_reentrant(&source, Some(&name));
            lifecycle.set_current_script(previous);
            if let Err(error) = result {
                log::warn!("inserted inline script failed: {}", error.describe());
                let _ = webapis::report_window_error(
                    &shared.window,
                    &error,
                    shared.document_url.as_str(),
                );
            }
        }
    }
}

/// Queues `element`'s external script and starts its download, or queues an
/// `error` event when the URL is invalid or blocked.
fn fetch_inserted_script(
    shared: &Arc<LoaderShared>,
    element: &Object,
    node: NodeID,
    src: &str,
    ordered: bool,
    nonce: Option<String>,
) {
    let url = if src.trim().is_empty() {
        Err("the script's src is empty".to_owned())
    } else {
        crate::load::subresource_url(&shared.document_url, src.trim()).and_then(|url| {
            if script_url_allowed(&shared.document_url, &shared.policy, &url, nonce.as_deref()) {
                Ok(url)
            } else {
                Err(format!("{url} is blocked by the document policy"))
            }
        })
    };
    let ticket = {
        let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
        let ticket = state.next_ticket;
        state.next_ticket += 1;
        state.pending.insert(
            ticket,
            PendingScript {
                element: element.clone(),
                node,
                ordered,
                url: url.as_ref().ok().map(ToString::to_string),
                result: url.as_ref().err().map(|reason| Err(reason.clone())),
            },
        );
        ticket
    };
    let Ok(url) = url else {
        return;
    };
    log::debug!("fetching inserted script {url}");
    let weak = Arc::downgrade(shared);
    let controller = Arc::clone(&shared.controller);
    let document_url = shared.document_url.clone();
    let policy = shared.policy.clone();
    let spawned = std::thread::Builder::new()
        .name("script-fetch".into())
        .spawn(move || {
            let result = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime
                    .block_on(crate::load::fetch_script(
                        &controller,
                        url.clone(),
                        &document_url,
                        policy,
                        nonce,
                    ))
                    .map_err(|error| format!("{url}: {error}")),
                Err(error) => Err(format!("could not start the network runtime: {error}")),
            };
            complete(&weak, ticket, result);
        });
    if let Err(error) = spawned {
        complete(
            &Arc::downgrade(shared),
            ticket,
            Err(format!("could not start the script download: {error}")),
        );
    }
}

fn complete(shared: &Weak<LoaderShared>, ticket: u64, result: Result<String, String>) {
    let Some(shared) = shared.upgrade() else {
        return;
    };
    if let Some(script) = shared
        .state
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .pending
        .get_mut(&ticket)
    {
        script.result = Some(result);
    }
    shared.completed.notify_all();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_types_follow_the_html_classic_script_rules() {
        assert!(matches!(script_kind(None, None), ScriptKind::Classic));
        assert!(matches!(script_kind(Some(""), None), ScriptKind::Classic));
        assert!(matches!(
            script_kind(Some(" Text/JavaScript; charset=utf-8"), None),
            ScriptKind::Classic
        ));
        assert!(matches!(
            script_kind(None, Some("javascript")),
            ScriptKind::Classic
        ));
        assert!(matches!(
            script_kind(Some("module"), None),
            ScriptKind::Module
        ));
        assert!(matches!(
            script_kind(Some("application/ld+json"), None),
            ScriptKind::Data
        ));
        assert!(matches!(
            script_kind(None, Some("vbscript")),
            ScriptKind::Data
        ));
    }
}
