//! The MCP protocol layer: JSON-RPC 2.0 messages over a line-oriented
//! transport.
//!
//! The stdio transport sends one JSON-RPC message per line, UTF-8 encoded,
//! with no embedded newlines. [`McpServer::handle_message`] maps one incoming
//! line to at most one outgoing line, which keeps the protocol testable
//! without pipes; [`McpServer::serve`] loops over a reader and writer.
//!
//! The server implements the `tools` capability. `resources/list` and
//! `prompts/list` answer with empty lists for clients that ask anyway. The
//! server never sends requests of its own, so responses from the client are
//! ignored.

use std::io::{self, BufRead, Write};

use serde_json::{Value, json};

use crate::backend::BrowserBackend;
use crate::tools::{self, CallError};

/// Protocol versions this server can speak, newest first. When a client asks
/// for one of these it is echoed back; otherwise the newest is offered.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

/// JSON-RPC error code: the message was not valid JSON.
pub const PARSE_ERROR: i64 = -32700;
/// JSON-RPC error code: the JSON was not a valid request object.
pub const INVALID_REQUEST: i64 = -32600;
/// JSON-RPC error code: the method does not exist.
pub const METHOD_NOT_FOUND: i64 = -32601;
/// JSON-RPC error code: the parameters were invalid, such as an unknown tool.
pub const INVALID_PARAMS: i64 = -32602;

/// The text of [`TOOL_GUIDE`], as a macro so constants can `concat!` it.
macro_rules! tool_guide {
    () => {
        "Start with `navigate` to open a page; it returns the title and the beginning of the \
         page text. Read more with `get_page_text`, list links with `get_links`, and locate \
         elements with `find_elements`. Elements are reported as [node N]; pass N as \
         `node_id` to `click` or `get_html`. Node ids change after every navigation. Use \
         `evaluate_js` to run JavaScript in the page and `get_console` to read its console \
         output. The engine is built from scratch and is still incomplete, so some pages may \
         render or behave differently from other browsers."
    };
}

/// How to use the tools, shared by every backend's instructions.
pub const TOOL_GUIDE: &str = tool_guide!();

/// Instructions for the headless browser, the default for [`McpServer::new`].
pub const HEADLESS_INSTRUCTIONS: &str = concat!(
    "This server controls the BYUI Browser engine without a window, with its own private \
     storage. ",
    tool_guide!()
);

/// An MCP server that exposes a [`BrowserBackend`] as tools.
pub struct McpServer<B> {
    backend: B,
    protocol_version: Option<String>,
    instructions: String,
}

impl<B: BrowserBackend> McpServer<B> {
    /// Creates a server that runs tool calls against `backend`, with
    /// [`HEADLESS_INSTRUCTIONS`] as its instructions.
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            protocol_version: None,
            instructions: HEADLESS_INSTRUCTIONS.to_owned(),
        }
    }

    /// Replaces the guidance sent to the client in the `initialize` result,
    /// which many clients add to the model's context. Describe how the
    /// backend differs (for example, that it drives a visible window) and
    /// include [`TOOL_GUIDE`].
    pub fn with_instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = instructions.into();
        self
    }

    /// The backend tool calls run against.
    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// Mutable access to the backend, for embedding hosts and tests.
    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    /// The protocol version agreed during `initialize`, or `None` before the
    /// client initialized.
    pub fn protocol_version(&self) -> Option<&str> {
        self.protocol_version.as_deref()
    }

    /// Handles one serialized JSON-RPC message (a request, a notification, or
    /// a batch array) and returns the serialized reply, or `None` when the
    /// message needs no reply, such as a notification.
    pub fn handle_message(&mut self, message: &str) -> Option<String> {
        let reply = match serde_json::from_str::<Value>(message) {
            Ok(value) => self.handle_value(value),
            Err(error) => Some(error_response(
                Value::Null,
                PARSE_ERROR,
                &format!("parse error: {error}"),
            )),
        };
        reply.map(|reply| reply.to_string())
    }

    /// Handles one parsed JSON-RPC message or batch array.
    pub fn handle_value(&mut self, message: Value) -> Option<Value> {
        match message {
            Value::Array(batch) if batch.is_empty() => {
                Some(error_response(Value::Null, INVALID_REQUEST, "empty batch"))
            }
            Value::Array(batch) => {
                let replies: Vec<Value> = batch
                    .into_iter()
                    .filter_map(|message| self.handle_single(message))
                    .collect();
                (!replies.is_empty()).then_some(Value::Array(replies))
            }
            message => self.handle_single(message),
        }
    }

    fn handle_single(&mut self, message: Value) -> Option<Value> {
        let Value::Object(mut object) = message else {
            return Some(error_response(
                Value::Null,
                INVALID_REQUEST,
                "a message must be a JSON object",
            ));
        };
        let id = object.remove("id");
        let Some(method) = object.get("method").and_then(Value::as_str) else {
            if object.contains_key("result") || object.contains_key("error") {
                // A response to a request; this server never sends any.
                return None;
            }
            return Some(error_response(
                id.unwrap_or(Value::Null),
                INVALID_REQUEST,
                "missing `method`",
            ));
        };
        let params = object.get("params").cloned().unwrap_or(Value::Null);
        let Some(id) = id else {
            // Notifications (`notifications/initialized`,
            // `notifications/cancelled`, ...) need no reply.
            log::debug!("mcp notification {method}");
            return None;
        };
        log::debug!("mcp request {method}");
        Some(match self.dispatch(method, &params) {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err((code, message)) => error_response(id, code, &message),
        })
    }

    fn dispatch(&mut self, method: &str, params: &Value) -> Result<Value, (i64, String)> {
        match method {
            "initialize" => Ok(self.initialize(params)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tools::definitions() })),
            "tools/call" => self.call_tool(params),
            "resources/list" => Ok(json!({ "resources": [] })),
            "resources/templates/list" => Ok(json!({ "resourceTemplates": [] })),
            "prompts/list" => Ok(json!({ "prompts": [] })),
            _ => Err((METHOD_NOT_FOUND, format!("method not found: {method}"))),
        }
    }

    fn initialize(&mut self, params: &Value) -> Value {
        let requested = params.get("protocolVersion").and_then(Value::as_str);
        let version = requested
            .filter(|version| SUPPORTED_PROTOCOL_VERSIONS.contains(version))
            .unwrap_or(SUPPORTED_PROTOCOL_VERSIONS[0]);
        let client = params
            .pointer("/clientInfo/name")
            .and_then(Value::as_str)
            .unwrap_or("unknown client");
        log::info!("mcp client {client} initialized with protocol {version}");
        self.protocol_version = Some(version.to_owned());
        json!({
            "protocolVersion": version,
            "capabilities": { "tools": { "listChanged": false } },
            "serverInfo": {
                "name": crate::SERVER_NAME,
                "title": "BYUI Browser",
                "version": crate::SERVER_VERSION,
            },
            "instructions": self.instructions,
        })
    }

    fn call_tool(&mut self, params: &Value) -> Result<Value, (i64, String)> {
        let name = params.get("name").and_then(Value::as_str).ok_or((
            INVALID_PARAMS,
            "tools/call needs a string `name`".to_owned(),
        ))?;
        let arguments = params.get("arguments").unwrap_or(&Value::Null);
        log::info!("mcp tool call {name}");
        match tools::call(&mut self.backend, name, arguments) {
            Ok(output) => {
                if output.is_error {
                    log::debug!("mcp tool {name} failed: {}", output.text);
                }
                Ok(output.to_json())
            }
            Err(CallError::UnknownTool(name)) => {
                Err((INVALID_PARAMS, format!("unknown tool: {name}")))
            }
        }
    }

    /// Serves MCP over a line-oriented transport until `input` ends.
    ///
    /// Each line of `input` is one message; each reply is written to `output`
    /// as one line and flushed immediately. Blank lines are skipped. Returns
    /// an error only when reading or writing fails.
    pub fn serve(&mut self, input: impl BufRead, mut output: impl Write) -> io::Result<()> {
        for line in input.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            if let Some(reply) = self.handle_message(&line) {
                output.write_all(reply.as_bytes())?;
                output.write_all(b"\n")?;
                output.flush()?;
            }
        }
        log::info!("mcp input closed; shutting down");
        Ok(())
    }
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message },
    })
}
