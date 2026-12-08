//! Lets an AI assistant drive this browser window over the Model Context
//! Protocol, when the shell is started with `--mcp`.
//!
//! The `mcp` crate supplies the protocol and tools; this module supplies a
//! [`mcp::BrowserBackend`] for the live window. The server runs on its own
//! thread and reads standard input, so the window stays responsive while a
//! tool call waits. Each operation reaches the window through one of two
//! paths:
//!
//! - Navigation and history go to the UI thread as [`McpRequest`]s inside
//!   [`UserEvent::Mcp`], and run exactly like the matching toolbar action.
//! - Reading the DOM, running scripts, and clicking go straight to the active
//!   tab's page session through a [`PageHandle`], the same session the
//!   window's mouse clicks reach. DOM changes are relayed to the window, so
//!   the user sees each click and script take effect.
//!
//! After every action the backend waits until the active tab is idle: no load
//! in flight, its scripts have run, and any navigation those scripts
//! requested (`location.href = ...`) has finished too.
//!
//! The assistant always works in the tab the user has selected. If the user
//! switches tabs, the next tool call acts on the new one.

use std::io;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use chrome::TabId;
use mcp::backend::{BackendError, BackendResult};
use mcp::{BrowserBackend, ClickOutcome, ConsoleEntry, ConsoleLevel, McpServer, PageSummary};
use winit::event_loop::EventLoopProxy;

use crate::app::UserEvent;
use crate::content::PageHandle;

/// Command-line flag that starts the MCP server alongside the window.
pub(crate) const FLAG: &str = "--mcp";

/// Help text for [`FLAG`], printed by `--help`.
pub(crate) const USAGE: &str = "\
Assistant options:
  --mcp                Let an AI assistant drive this window over the Model
                       Context Protocol on standard input and output. The
                       browser quits when the assistant disconnects.";

/// Longest a single tool call waits for a page to load or answer.
const TIMEOUT: Duration = Duration::from_secs(30);

/// Instructions sent to the client in the `initialize` result.
const INSTRUCTIONS: &str = "This server controls the BYUI Browser window the user has open, \
in the tab they have selected; the user sees every page you open and every click. It uses \
the user's own browser profile, so treat signed-in pages with care and do not submit forms \
or make purchases unless asked. If a page shows a dialog (alert), the user has to dismiss \
it in the window before the page can continue.";

/// The active tab, as the UI thread reports it once the tab is idle.
pub(crate) struct ActivePage {
    /// The tab being described.
    pub tab: TabId,
    /// Incremented by the window each time the tab shows a new document.
    pub document_id: u64,
    /// URL of the document, or the address that failed to load.
    pub url: String,
    /// `true` when the tab shows the built-in error page for `url`.
    pub failed: bool,
    /// The tab's page session.
    pub page: PageHandle,
    /// The tab's DevTools console, which page scripts write to.
    pub console: Arc<Mutex<devtools::Console>>,
}

/// Work the MCP thread asks the UI thread to do.
pub(crate) enum McpRequest {
    /// Answer with the active tab once it is idle: nothing is loading and the
    /// current document's scripts have been started.
    WhenIdle(mpsc::Sender<ActivePage>),
    /// Load `address` in the active tab, as if typed in the address bar.
    Navigate(String),
    /// Press Back; answers `false` when there is no earlier entry.
    Back(mpsc::Sender<bool>),
    /// Press Forward; answers `false` when there is no later entry.
    Forward(mpsc::Sender<bool>),
    /// Press Reload.
    Reload,
    /// The client disconnected; close the browser it started.
    Closed,
}

/// Starts the MCP server on a background thread that serves standard input
/// and output, and closes the browser when the client disconnects.
pub(crate) fn spawn(proxy: EventLoopProxy<UserEvent>) {
    log::info!("MCP server listening on standard input and output");
    let spawned = thread::Builder::new().name("mcp".into()).spawn(move || {
        let backend = ShellBackend {
            proxy: proxy.clone(),
            timeout: TIMEOUT,
        };
        let instructions = format!("{INSTRUCTIONS} {}", mcp::server::TOOL_GUIDE);
        let mut server = McpServer::new(backend).with_instructions(instructions);
        let stdin = io::stdin();
        if let Err(error) = server.serve(stdin.lock(), io::stdout().lock()) {
            log::error!("MCP transport failed: {error}");
        }
        log::info!("MCP client disconnected; closing the browser");
        let _ = proxy.send_event(UserEvent::Mcp(McpRequest::Closed));
    });
    if let Err(error) = spawned {
        log::error!("could not start the MCP server thread: {error}");
    }
}

/// A [`BrowserBackend`] that drives the live window. Lives on the MCP thread.
pub(crate) struct ShellBackend {
    proxy: EventLoopProxy<UserEvent>,
    timeout: Duration,
}

impl ShellBackend {
    fn send(&self, request: McpRequest) -> BackendResult<()> {
        self.proxy
            .send_event(UserEvent::Mcp(request))
            .map_err(|_| BackendError::new("the browser window has closed"))
    }

    fn wait<T>(&self, receiver: &mpsc::Receiver<T>, what: &str) -> BackendResult<T> {
        receiver
            .recv_timeout(self.timeout)
            .map_err(|error| match error {
                mpsc::RecvTimeoutError::Timeout => BackendError::new(format!(
                    "{what} did not finish within {} seconds; the page may still be loading, \
                 or the window may be minimized or waiting for a dialog",
                    self.timeout.as_secs_f64()
                )),
                mpsc::RecvTimeoutError::Disconnected => {
                    BackendError::new("the browser window has closed")
                }
            })
    }

    /// The active tab once it is idle.
    fn when_idle(&self) -> BackendResult<ActivePage> {
        let (sender, receiver) = mpsc::channel();
        self.send(McpRequest::WhenIdle(sender))?;
        self.wait(&receiver, "the page")
    }

    /// Waits until the active tab is idle, its scripts have finished, and
    /// every navigation they requested has finished as well. Returns the
    /// settled tab and the first startup script error of its document.
    fn settled(&self) -> BackendResult<(ActivePage, Option<String>)> {
        let mut active = self.when_idle()?;
        for _ in 0..=mcp::headless::MAX_SCRIPT_NAVIGATIONS {
            let script_error = active
                .page
                .settle(self.timeout)
                .map_err(BackendError::new)?;
            // A navigation the scripts requested is queued ahead of this
            // request, so the window has started it before answering.
            let next = self.when_idle()?;
            if next.tab == active.tab && next.document_id == active.document_id {
                return Ok((active, script_error));
            }
            active = next;
        }
        Err(BackendError::new(format!(
            "stopped after {} script navigations in a row; the page may redirect in a loop",
            mcp::headless::MAX_SCRIPT_NAVIGATIONS
        )))
    }

    /// Waits for the result of a navigation the window has started.
    fn finish_navigation(&self) -> BackendResult<PageSummary> {
        let (active, script_error) = self.settled()?;
        if active.failed {
            return Err(BackendError::new(format!(
                "could not load {}; the window shows the error page, which get_page_text \
                 can read",
                active.url
            )));
        }
        Ok(PageSummary {
            url: active.url,
            script_errors: script_error.into_iter().collect(),
        })
    }

    /// Waits for anything keyboard input started and reports whether it
    /// navigated away from `before`.
    fn key_outcome(
        &self,
        before: &ActivePage,
        default_allowed: bool,
    ) -> BackendResult<ClickOutcome> {
        let (after, script_error) = self.settled()?;
        if after.tab != before.tab || after.document_id != before.document_id {
            if after.failed {
                return Err(BackendError::new(format!(
                    "the key press navigated to {}, which could not load",
                    after.url
                )));
            }
            return Ok(ClickOutcome::Navigated(PageSummary {
                url: after.url,
                script_errors: script_error.into_iter().collect(),
            }));
        }
        Ok(ClickOutcome::Handled { default_allowed })
    }

    fn live_document(&self, active: &ActivePage) -> BackendResult<html::HTMLDocument> {
        active
            .page
            .document(self.timeout)
            .map_err(BackendError::new)?
            .ok_or_else(BackendError::no_page)
    }
}

impl BrowserBackend for ShellBackend {
    fn navigate(&mut self, address: &str) -> BackendResult<PageSummary> {
        let address = address.trim();
        if address.is_empty() {
            return Err(BackendError::new("the address is empty"));
        }
        self.send(McpRequest::Navigate(address.to_owned()))?;
        self.finish_navigation()
    }

    fn go_back(&mut self) -> BackendResult<PageSummary> {
        let (sender, receiver) = mpsc::channel();
        self.send(McpRequest::Back(sender))?;
        if !self.wait(&receiver, "going back")? {
            return Err(BackendError::new("there is no earlier page in history"));
        }
        self.finish_navigation()
    }

    fn go_forward(&mut self) -> BackendResult<PageSummary> {
        let (sender, receiver) = mpsc::channel();
        self.send(McpRequest::Forward(sender))?;
        if !self.wait(&receiver, "going forward")? {
            return Err(BackendError::new("there is no later page in history"));
        }
        self.finish_navigation()
    }

    fn reload(&mut self) -> BackendResult<PageSummary> {
        self.send(McpRequest::Reload)?;
        self.finish_navigation()
    }

    fn current_url(&self) -> Option<String> {
        self.when_idle()
            .ok()
            .map(|active| active.url)
            .filter(|url| !url.is_empty())
    }

    fn document(&self) -> BackendResult<html::HTMLDocument> {
        let active = self.when_idle()?;
        self.live_document(&active)
    }

    fn evaluate(&mut self, source: &str) -> BackendResult<String> {
        let before = self.when_idle()?;
        let result = before.page.evaluate(source, self.timeout);
        let (after, _) = self.settled()?;
        let value = result.map_err(|error| BackendError::new(format!("script error: {error}")))?;
        if after.tab == before.tab && after.document_id != before.document_id {
            return Ok(format!("{value}\n(the script navigated to {})", after.url));
        }
        Ok(value)
    }

    fn click(&mut self, node: html::NodeID) -> BackendResult<ClickOutcome> {
        let before = self.when_idle()?;
        let document = self.live_document(&before)?;
        if mcp::dom::element(&document, node).is_none() || !mcp::dom::is_connected(&document, node)
        {
            return Err(BackendError::new(format!(
                "node {} is not an element on the current page",
                node.get()
            )));
        }
        let default_allowed = before
            .page
            .click(node, self.timeout)
            .map_err(BackendError::new)?;
        let (after, script_error) = self.settled()?;
        if after.tab != before.tab || after.document_id != before.document_id {
            if after.failed {
                return Err(BackendError::new(format!(
                    "the click navigated to {}, which could not load",
                    after.url
                )));
            }
            return Ok(ClickOutcome::Navigated(PageSummary {
                url: after.url,
                script_errors: script_error.into_iter().collect(),
            }));
        }
        if default_allowed {
            // Read the link after listeners ran: they may have changed it.
            let document = self.live_document(&after)?;
            if let Some(href) = mcp::dom::enclosing_link(&document, node, Some(&after.url))
                && !mcp::dom::same_document(&after.url, &href)
            {
                self.send(McpRequest::Navigate(href))?;
                return self.finish_navigation().map(ClickOutcome::Navigated);
            }
        }
        Ok(ClickOutcome::Handled { default_allowed })
    }

    fn type_text(&mut self, node: Option<html::NodeID>, text: &str) -> BackendResult<ClickOutcome> {
        let before = self.when_idle()?;
        before
            .page
            .type_text(node, text, self.timeout)
            .map_err(BackendError::new)?;
        self.key_outcome(&before, true)
    }

    fn press_key(
        &mut self,
        key: &str,
        modifiers: browser::KeyModifiers,
    ) -> BackendResult<ClickOutcome> {
        let before = self.when_idle()?;
        let mut input = browser::KeyInput::new(key);
        input.modifiers = modifiers;
        let outcome = before
            .page
            .press_key(input, self.timeout)
            .map_err(BackendError::new)?;
        self.key_outcome(&before, outcome.allowed)
    }

    fn console(&mut self, clear: bool) -> Vec<ConsoleEntry> {
        let Ok(active) = self.when_idle() else {
            return Vec::new();
        };
        let Ok(mut console) = active.console.lock() else {
            return Vec::new();
        };
        let entries = console
            .entries()
            .iter()
            .map(|entry| ConsoleEntry {
                level: match entry.level {
                    devtools::Level::Log => ConsoleLevel::Log,
                    devtools::Level::Warn => ConsoleLevel::Warn,
                    devtools::Level::Error => ConsoleLevel::Error,
                },
                message: entry.message.clone(),
            })
            .collect();
        if clear {
            console.clear();
        }
        entries
    }
}
