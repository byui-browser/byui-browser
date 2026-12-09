//! The browser operations MCP tools are built on.
//!
//! [`BrowserBackend`] keeps the tool layer independent of how pages are
//! hosted. [`crate::headless::HeadlessBrowser`] runs pages without a window;
//! a native shell could implement the same trait to let an assistant drive
//! the window the user is looking at.

use std::fmt;

/// Severity of a [`ConsoleEntry`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConsoleLevel {
    /// `console.log`, `console.info`, `console.debug`, and `print`.
    Log,
    /// `console.warn`.
    Warn,
    /// `console.error` and uncaught script errors.
    Error,
    /// A message the page passed to `alert()`.
    Alert,
}

impl ConsoleLevel {
    /// Lowercase label used in tool output, such as `"warn"`.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Log => "log",
            Self::Warn => "warn",
            Self::Error => "error",
            Self::Alert => "alert",
        }
    }
}

/// One message a page wrote to the console, raised with `alert()`, or failed
/// with while running a script.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConsoleEntry {
    /// How severe the message is.
    pub level: ConsoleLevel,
    /// The message text, with the console arguments joined by spaces.
    pub message: String,
}

impl fmt::Display for ConsoleEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.level.label(), self.message)
    }
}

/// What a backend reports after it shows a new document.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PageSummary {
    /// The final URL of the document, after redirects and script-initiated
    /// navigations.
    pub url: String,
    /// Errors thrown by the page's own scripts while it loaded, in order.
    /// Loading continues past them, so a page can be usable despite errors.
    pub script_errors: Vec<String>,
}

/// What happened after a backend delivered a click.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ClickOutcome {
    /// Listeners ran and the same document is still showing.
    Handled {
        /// `false` when a listener called `preventDefault()`.
        default_allowed: bool,
    },
    /// The click navigated: a link was followed or a script changed
    /// `location`.
    Navigated(PageSummary),
}

/// An operation the backend could not complete, as a message an assistant can
/// act on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BackendError(pub String);

impl BackendError {
    /// Creates an error from any displayable message.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    /// The error used when an operation needs a page but none is open.
    pub fn no_page() -> Self {
        Self::new("no page is open; call the `navigate` tool first")
    }
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for BackendError {}

/// Result type for [`BrowserBackend`] operations.
pub type BackendResult<T> = Result<T, BackendError>;

/// A browser the MCP tools can drive.
///
/// All methods run on the thread that owns the backend; implementations that
/// host page scripts are usually not `Send`, so the server calls them from a
/// single thread.
pub trait BrowserBackend {
    /// Loads `address` (a URL, or text the address bar would accept, such as
    /// `example.com`) as a new history entry and runs its scripts.
    fn navigate(&mut self, address: &str) -> BackendResult<PageSummary>;

    /// Goes back one history entry and loads it again.
    fn go_back(&mut self) -> BackendResult<PageSummary>;

    /// Goes forward one history entry and loads it again.
    fn go_forward(&mut self) -> BackendResult<PageSummary>;

    /// Loads the current history entry again.
    fn reload(&mut self) -> BackendResult<PageSummary>;

    /// The URL of the document showing now, or `None` before the first
    /// navigation.
    fn current_url(&self) -> Option<String>;

    /// A copy of the live DOM, including changes scripts made. Node IDs in the
    /// copy are the ones [`Self::click`] accepts.
    fn document(&self) -> BackendResult<html::HTMLDocument>;

    /// Evaluates `source` as a classic script in the page and returns the
    /// completion value converted to a string.
    fn evaluate(&mut self, source: &str) -> BackendResult<String>;

    /// Delivers a user click to the element `node` from [`Self::document`].
    /// Follows the enclosing link when listeners allowed the default action.
    fn click(&mut self, node: html::NodeID) -> BackendResult<ClickOutcome>;

    /// Focuses `node` (when given; otherwise the focused element is used)
    /// and types `text` key by key, as a user would: each character fires
    /// `keydown`, `keypress`, `beforeinput`, `input`, and `keyup`, and
    /// `'\n'` presses Enter, which submits the field's form.
    fn type_text(&mut self, node: Option<html::NodeID>, text: &str) -> BackendResult<ClickOutcome>;

    /// Presses and releases one key, named by its UI Events `key` value
    /// (`"Enter"`, `"Tab"`, `"ArrowLeft"`, `"a"`, ...), with `modifiers`
    /// held. The key goes to the focused element and runs its default
    /// action, such as submitting a form on Enter.
    fn press_key(
        &mut self,
        key: &str,
        modifiers: browser::KeyModifiers,
    ) -> BackendResult<ClickOutcome>;

    /// Returns console messages recorded since the last call with
    /// `clear = true`, oldest first. With `clear`, they are forgotten.
    fn console(&mut self, clear: bool) -> Vec<ConsoleEntry>;
}
