//! A windowless browser for MCP tools, built on the same page loader and
//! script host as the native shells.
//!
//! [`HeadlessBrowser`] loads pages with [`browser::PageLoader`], runs their
//! scripts in a [`browser::PageSession`], and keeps a simple back/forward
//! history. Storage is in memory by default, so an assistant's browsing does
//! not read or change the user's profile.
//!
//! # Limitations
//!
//! - Pages are not laid out or painted, so layout-dependent script APIs see
//!   the configured viewport size but no element geometry.
//! - Local files are not served: the loader is built without a file-access
//!   grant, so `file:` URLs fail like they do in a shell that was not granted
//!   a folder.
//! - The page's event loop runs only while the browser is handling a tool
//!   call: after each load it runs until the page is idle or
//!   [`HeadlessOptions::settle_time`] passes, and every later tool call first
//!   runs the timers, animation frames (on a 16 ms cadence), and inserted
//!   scripts that came due since the previous call. Nothing runs between
//!   tool calls, so a page polling with `setInterval` catches up in one
//!   burst rather than ticking in real time.

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use browser::{BrowserRuntime, Page, PageLoader, PageSession};
use net::Url;
use webapis::{AlertSink, ConsoleSink, NavigationBehavior, ViewportSize};

use crate::backend::{
    BackendError, BackendResult, BrowserBackend, ClickOutcome, ConsoleEntry, ConsoleLevel,
    PageSummary,
};

/// How many script-initiated navigations (such as `location.href = ...` in a
/// load handler) one tool call follows before giving up, to stop redirect
/// loops.
pub const MAX_SCRIPT_NAVIGATIONS: usize = 8;

/// Settings for a [`HeadlessBrowser`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HeadlessOptions {
    /// Longest time one page load (the document and its subresources) may
    /// take before the tool call fails.
    pub load_timeout: Duration,
    /// Viewport size in CSS pixels exposed to scripts as
    /// `window.innerWidth` and `window.innerHeight`.
    pub viewport: ViewportSize,
    /// Most console entries kept; the oldest are dropped first.
    pub console_capacity: usize,
    /// Longest time the page's event loop keeps running after a load so
    /// timers, animation frames, and scripts inserted by page scripts can
    /// finish. Loading stops waiting earlier once nothing is scheduled.
    pub settle_time: Duration,
}

impl Default for HeadlessOptions {
    fn default() -> Self {
        Self {
            load_timeout: Duration::from_secs(30),
            viewport: ViewportSize {
                width: 1280,
                height: 800,
            },
            console_capacity: 1000,
            settle_time: Duration::from_secs(1),
        }
    }
}

/// Console and alert output shared with page realms.
struct ConsoleLog {
    entries: Mutex<VecDeque<ConsoleEntry>>,
    capacity: usize,
}

impl ConsoleLog {
    fn push(&self, level: ConsoleLevel, message: &str) {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if entries.len() >= self.capacity.max(1) {
            entries.pop_front();
        }
        entries.push_back(ConsoleEntry {
            level,
            message: message.to_owned(),
        });
    }

    fn snapshot(&self, clear: bool) -> Vec<ConsoleEntry> {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if clear {
            entries.drain(..).collect()
        } else {
            entries.iter().cloned().collect()
        }
    }
}

impl ConsoleSink for ConsoleLog {
    fn log(&self, message: &str) {
        self.push(ConsoleLevel::Log, message);
    }

    fn warn(&self, message: &str) {
        self.push(ConsoleLevel::Warn, message);
    }

    fn error(&self, message: &str) {
        self.push(ConsoleLevel::Error, message);
    }
}

impl AlertSink for ConsoleLog {
    fn alert(&self, message: &str) {
        // A headless page has no one to dismiss the dialog; record it and let
        // the script continue as if it was dismissed.
        self.push(ConsoleLevel::Alert, message);
    }
}

/// A navigation a page script requested, waiting for the browser to act.
type PendingNavigation = Arc<Mutex<Option<(Url, NavigationBehavior)>>>;

/// How a load changes the history list.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HistoryUpdate {
    /// Drop forward entries and add a new one.
    Push,
    /// Overwrite the current entry.
    Replace,
    /// Move to this index (back or forward) and record the final URL there.
    Traverse(usize),
}

/// A browser without a window, driven through [`BrowserBackend`].
pub struct HeadlessBrowser {
    runtime: BrowserRuntime,
    loader: PageLoader,
    options: HeadlessOptions,
    console: Arc<ConsoleLog>,
    pending: PendingNavigation,
    session: Option<PageSession>,
    history: Vec<String>,
    index: usize,
}

impl HeadlessBrowser {
    /// Starts a browser with in-memory storage.
    ///
    /// Fails only when the operating system refuses to start the loader's
    /// background runtime.
    pub fn new(options: HeadlessOptions) -> io::Result<Self> {
        Self::with_runtime(BrowserRuntime::in_memory(), options)
    }

    /// Starts a browser on an existing runtime, for example one opened on a
    /// persistent profile with [`BrowserRuntime::open`]. Navigation and script
    /// fetches share its session cookies and current permission policy.
    pub fn with_runtime(runtime: BrowserRuntime, options: HeadlessOptions) -> io::Result<Self> {
        let loader = PageLoader::with_runtime(&runtime)?;
        Ok(Self {
            runtime,
            loader,
            options,
            console: Arc::new(ConsoleLog {
                entries: Mutex::new(VecDeque::new()),
                capacity: options.console_capacity,
            }),
            pending: Arc::new(Mutex::new(None)),
            session: None,
            history: Vec::new(),
            index: 0,
        })
    }

    /// The options this browser was started with.
    pub fn options(&self) -> HeadlessOptions {
        self.options
    }

    /// The history list, oldest first, and the index of the current entry.
    /// Empty before the first navigation.
    pub fn history(&self) -> (&[String], usize) {
        (&self.history, self.index)
    }

    /// Downloads `address` and its subresources, waiting at most the load
    /// timeout.
    fn fetch(&self, address: &str, initiating_document: Option<Url>) -> BackendResult<Page> {
        let (sender, receiver) = mpsc::channel();
        self.loader.load_with_redirects_from(
            address,
            initiating_document,
            |_| {},
            move |navigation| {
                let _ = sender.send(navigation);
            },
        );
        let navigation = receiver
            .recv_timeout(self.options.load_timeout)
            .map_err(|_| {
                BackendError::new(format!(
                    "loading {address} did not finish within {} seconds",
                    self.options.load_timeout.as_secs_f64()
                ))
            })?;
        navigation.result.map_err(|error| {
            BackendError::new(format!("could not load {}: {error}", navigation.address))
        })
    }

    /// Takes the navigation a script requested, if any.
    fn take_pending(&self) -> Option<(Url, NavigationBehavior)> {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    /// Opens a script session for a downloaded page and pumps its startup
    /// work. Returns the script errors it reported.
    fn open(&mut self, page: &Page) -> BackendResult<Vec<String>> {
        // Drop the previous document first so its listeners cannot run.
        self.session = None;
        let controller = self.runtime.request_controller(None);
        let pending = Arc::clone(&self.pending);
        let navigate = Arc::new(move |url: Url, behavior: NavigationBehavior| {
            *pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((url, behavior));
        });
        let session = self
            .runtime
            .open_page_with_viewport_and_navigation(
                page,
                Arc::clone(&self.console) as Arc<dyn ConsoleSink>,
                Arc::clone(&self.console) as Arc<dyn AlertSink>,
                controller,
                self.runtime.security_context_for_url(&page.url),
                1.0,
                Some(self.options.viewport),
                navigate,
            )
            .map_err(|error| BackendError::new(format!("could not start the page: {error}")))?;
        let mut errors: Vec<String> = session
            .initial_script_errors()
            .iter()
            .map(js::JsError::describe)
            .collect();
        // Let timer chains, animation frames, and inserted scripts queued
        // during load run, so content scripts render "later" is present.
        if let Err(error) = session.run_until_idle(self.options.settle_time) {
            errors.push(error.to_string());
        }
        for error in &errors {
            self.console.push(ConsoleLevel::Error, error);
        }
        self.session = Some(session);
        Ok(errors)
    }

    /// Loads `address`, follows script navigations it triggers, and updates
    /// history. When the first load fails the previous page stays open; when
    /// a later script navigation fails, the last page that opened stays open
    /// and is recorded in history.
    fn show(
        &mut self,
        address: &str,
        update: HistoryUpdate,
        mut initiating_document: Option<Url>,
    ) -> BackendResult<PageSummary> {
        // A stale request from the previous page must not redirect this one.
        self.take_pending();
        let mut address = address.to_owned();
        let mut script_errors = Vec::new();
        // The URL of the page this call opened most recently, if any.
        let mut opened: Option<String> = None;
        let fail = |browser: &mut Self, opened: Option<String>, error: BackendError| {
            if let Some(url) = opened {
                browser.record(update, &url);
            }
            Err(error)
        };
        for _ in 0..=MAX_SCRIPT_NAVIGATIONS {
            log::info!("mcp navigating to {address}");
            let page = match self.fetch(&address, initiating_document.take()) {
                Ok(page) => page,
                Err(error) => return fail(self, opened, error),
            };
            let url = page.url.clone();
            match self.open(&page) {
                Ok(errors) => script_errors.extend(errors),
                Err(error) => return fail(self, opened, error),
            }
            opened = Some(url.clone());
            match self.take_pending() {
                Some((next, _)) if !same_document(&url, &next) => {
                    log::debug!("page script navigated from {url} to {next}");
                    initiating_document = Url::parse(&url).ok();
                    address = next.to_string();
                }
                pending => {
                    let url = pending.map_or(url, |(next, _)| next.to_string());
                    self.record(update, &url);
                    return Ok(PageSummary { url, script_errors });
                }
            }
        }
        fail(
            self,
            opened,
            BackendError::new(format!(
                "stopped after {MAX_SCRIPT_NAVIGATIONS} script navigations in a row; the page \
                 may redirect in a loop"
            )),
        )
    }

    fn record(&mut self, update: HistoryUpdate, url: &str) {
        match update {
            HistoryUpdate::Push => {
                if !self.history.is_empty() {
                    self.history.truncate(self.index + 1);
                }
                self.history.push(url.to_owned());
                self.index = self.history.len() - 1;
            }
            HistoryUpdate::Replace if !self.history.is_empty() => {
                self.history[self.index] = url.to_owned();
            }
            HistoryUpdate::Replace => {
                self.history.push(url.to_owned());
                self.index = 0;
            }
            HistoryUpdate::Traverse(index) => {
                self.index = index;
                self.history[index] = url.to_owned();
            }
        }
    }

    /// Acts on a navigation a script requested during a click or evaluation.
    /// `None` when there was none or it only changed the fragment.
    fn follow_pending(&mut self) -> Option<BackendResult<PageSummary>> {
        let (url, behavior) = self.take_pending()?;
        let current = self.current_url().unwrap_or_default();
        if same_document(&current, &url) && behavior != NavigationBehavior::Reload {
            let url = url.to_string();
            self.record(HistoryUpdate::Push, &url);
            return None;
        }
        let update = match behavior {
            // Headless mode has one browsing context; a new-tab request
            // navigates it like a link without a target.
            NavigationBehavior::Auto | NavigationBehavior::NewTab { .. } => HistoryUpdate::Push,
            NavigationBehavior::Replace
            | NavigationBehavior::Reload
            | NavigationBehavior::History => HistoryUpdate::Replace,
        };
        Some(self.show(url.as_str(), update, Url::parse(&current).ok()))
    }

    /// Reads the initiating URL from browser history, never from page input.
    fn document_url(&self) -> Option<Url> {
        self.current_url().and_then(|url| Url::parse(&url).ok())
    }

    fn session(&self) -> BackendResult<&PageSession> {
        self.session.as_ref().ok_or_else(BackendError::no_page)
    }

    /// Runs the page tasks that came due since the previous tool call, such
    /// as elapsed timers and finished script downloads, without waiting.
    fn catch_up(&self) {
        if let Some(session) = &self.session
            && let Err(error) = session.run_pending_tasks()
        {
            self.console.push(ConsoleLevel::Error, &error.to_string());
        }
    }
}

/// Whether `next` differs from `current` only in its fragment; see
/// [`crate::dom::same_document`].
fn same_document(current: &str, next: &Url) -> bool {
    crate::dom::same_document(current, next.as_str())
}

impl BrowserBackend for HeadlessBrowser {
    fn navigate(&mut self, address: &str) -> BackendResult<PageSummary> {
        let address = address.trim();
        if address.is_empty() {
            return Err(BackendError::new("the address is empty"));
        }
        self.show(address, HistoryUpdate::Push, None)
    }

    fn go_back(&mut self) -> BackendResult<PageSummary> {
        if self.history.is_empty() || self.index == 0 {
            return Err(BackendError::new("there is no earlier page in history"));
        }
        let target = self.index - 1;
        let address = self.history[target].clone();
        self.show(
            &address,
            HistoryUpdate::Traverse(target),
            self.document_url(),
        )
    }

    fn go_forward(&mut self) -> BackendResult<PageSummary> {
        let target = self.index + 1;
        let Some(address) = self.history.get(target).cloned() else {
            return Err(BackendError::new("there is no later page in history"));
        };
        self.show(
            &address,
            HistoryUpdate::Traverse(target),
            self.document_url(),
        )
    }

    fn reload(&mut self) -> BackendResult<PageSummary> {
        let address = self.current_url().ok_or_else(BackendError::no_page)?;
        self.show(&address, HistoryUpdate::Replace, self.document_url())
    }

    fn current_url(&self) -> Option<String> {
        self.history.get(self.index).cloned()
    }

    fn document(&self) -> BackendResult<html::HTMLDocument> {
        self.catch_up();
        Ok(self.session()?.live_document())
    }

    fn evaluate(&mut self, source: &str) -> BackendResult<String> {
        self.catch_up();
        let result = self.session()?.evaluate_script(source);
        let value = match result {
            Ok(value) => value.to_string(),
            Err(error) => {
                // Still honor a navigation the script requested before it
                // threw, so the browser state matches what the page did.
                if let Some(Err(navigation_error)) = self.follow_pending() {
                    log::warn!("navigation after failed script also failed: {navigation_error}");
                }
                return Err(BackendError::new(format!("script error: {error}")));
            }
        };
        match self.follow_pending() {
            None => Ok(value),
            Some(Ok(page)) => Ok(format!("{value}\n(the script navigated to {})", page.url)),
            Some(Err(error)) => Err(BackendError::new(format!(
                "the script returned {value} but its navigation failed: {error}"
            ))),
        }
    }

    fn type_text(&mut self, node: Option<html::NodeID>, text: &str) -> BackendResult<ClickOutcome> {
        let session = self.session()?;
        if let Some(node) = node {
            let focused = session
                .focus_element(node)
                .map_err(|error| BackendError::new(error.to_string()))?;
            if !focused {
                return Err(BackendError::new(format!(
                    "node {} cannot take keyboard focus",
                    node.get()
                )));
            }
        }
        if let Err(error) = session.type_text(text) {
            self.console.push(ConsoleLevel::Error, &error.to_string());
        }
        if let Some(result) = self.follow_pending() {
            return result.map(ClickOutcome::Navigated);
        }
        Ok(ClickOutcome::Handled {
            default_allowed: true,
        })
    }

    fn press_key(
        &mut self,
        key: &str,
        modifiers: browser::KeyModifiers,
    ) -> BackendResult<ClickOutcome> {
        let session = self.session()?;
        let mut input = browser::KeyInput::new(key);
        input.modifiers = modifiers;
        let default_allowed = match session.press_key(&input) {
            Ok(outcome) => {
                let _ = session.release_key(&input);
                outcome.allowed
            }
            Err(error) => {
                self.console.push(ConsoleLevel::Error, &error.to_string());
                true
            }
        };
        if let Some(result) = self.follow_pending() {
            return result.map(ClickOutcome::Navigated);
        }
        Ok(ClickOutcome::Handled { default_allowed })
    }

    fn click(&mut self, node: html::NodeID) -> BackendResult<ClickOutcome> {
        self.catch_up();
        let session = self.session()?;
        let document = session.live_document();
        if crate::dom::element(&document, node).is_none()
            || !crate::dom::is_connected(&document, node)
        {
            return Err(BackendError::new(format!(
                "node {} is not an element on the current page",
                node.get()
            )));
        }
        let default_allowed = match session.dispatch_click_at(node) {
            Ok(js::Value::Boolean(allowed)) => allowed,
            Ok(_) => true,
            Err(error) => {
                self.console.push(ConsoleLevel::Error, &error.to_string());
                true
            }
        };
        if let Some(result) = self.follow_pending() {
            return result.map(ClickOutcome::Navigated);
        }
        if default_allowed {
            // Read the link after listeners ran: they may have changed it.
            let document = self.session()?.live_document();
            let current = self.current_url();
            if let Some(href) = crate::dom::enclosing_link(&document, node, current.as_deref()) {
                let next = Url::parse(&href).ok();
                if let (Some(current), Some(next)) = (&current, &next)
                    && same_document(current, next)
                {
                    self.record(HistoryUpdate::Push, next.as_str());
                    return Ok(ClickOutcome::Handled { default_allowed });
                }
                return self
                    .show(&href, HistoryUpdate::Push, self.document_url())
                    .map(ClickOutcome::Navigated);
            }
        }
        Ok(ClickOutcome::Handled { default_allowed })
    }

    fn console(&mut self, clear: bool) -> Vec<ConsoleEntry> {
        self.catch_up();
        self.console.snapshot(clear)
    }
}
