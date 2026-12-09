//! Model Context Protocol (MCP) server that lets AI assistants drive the
//! browser.
//!
//! **Owning team**: Devtools Team
//!
//! [MCP](https://modelcontextprotocol.io) is the JSON-RPC based protocol AI
//! clients such as Claude Code, Claude Desktop, and VS Code use to call tools
//! that live outside the model. This crate exposes the browser engine as a set
//! of MCP tools: an assistant can open pages, read their text and links, find
//! and click elements, run JavaScript, and read the console.
//!
//! # Layers
//!
//! - [`server::McpServer`] speaks the protocol: it parses JSON-RPC messages,
//!   negotiates the protocol version, lists tools, and routes `tools/call`
//!   requests. It is transport-agnostic; [`server::McpServer::serve`] runs it
//!   over any line-oriented reader and writer, such as standard input and
//!   output.
//! - [`tools`] defines each tool's name, description, and JSON input schema,
//!   and turns a call into backend operations and a text result.
//! - [`backend::BrowserBackend`] is the small set of operations the tools need
//!   from a browser. [`headless::HeadlessBrowser`] implements it with the same
//!   page loader and script host as the native shells, without a window. The
//!   native shell (`platforms/shell`) implements it too, to let an assistant
//!   drive the window the user sees when started with `--mcp`.
//! - [`dom`] reads snapshots of the live DOM: readable page text, links,
//!   element summaries, and selector matching.
//!
//! # Running
//!
//! Two programs speak MCP on standard input and output and log to standard
//! error, so an MCP client can launch either one directly:
//!
//! ```bash
//! cargo run -p mcp --bin byui-browser-mcp   # headless, private storage
//! cargo run -p browser-linux -- --mcp       # the real window (any shell)
//! ```
//!
//! See the crate README for client configuration.
//!
//! # Limitations
//!
//! There is no screenshot tool and no coordinate-based clicking yet (the
//! headless backend does not lay out or paint pages at all). Elements are
//! addressed by CSS selector, visible text, or the node IDs that [`tools`]
//! report. Selectors are matched by the engine's CSS selector matcher, the
//! same one `querySelectorAll` uses (combinators, attribute selectors, and
//! structural pseudo-classes included).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod backend;
pub mod cli;
pub mod dom;
pub mod headless;
pub mod server;
pub mod tools;

pub use backend::{BrowserBackend, ClickOutcome, ConsoleEntry, ConsoleLevel, PageSummary};
pub use headless::{HeadlessBrowser, HeadlessOptions};
pub use server::McpServer;

/// Name this server reports to MCP clients in `serverInfo.name`.
pub const SERVER_NAME: &str = "byui-browser";

/// Version this server reports to MCP clients in `serverInfo.version`; the
/// workspace package version.
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
