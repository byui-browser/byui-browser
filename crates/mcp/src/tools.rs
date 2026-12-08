//! The MCP tools the server offers, and how each call runs against a
//! [`BrowserBackend`].
//!
//! Each tool returns plain text written for a language model to read. Element
//! listings put a `[node N]` prefix on every element; `N` can be passed back
//! as `node_id` to `click` or `get_html` until the next navigation.

use html::{HTMLDocument, NodeID};
use serde_json::{Map, Value, json};

use crate::backend::{BrowserBackend, ClickOutcome, PageSummary};
use crate::dom;

/// Characters of page text included after a navigation.
const PREVIEW_CHARS: usize = 1500;
/// Default and maximum characters returned by `get_page_text`.
const DEFAULT_TEXT_CHARS: usize = 20_000;
/// Default and maximum characters returned by `get_html`.
const DEFAULT_HTML_CHARS: usize = 50_000;
/// Default number of elements listed by `find_elements`.
const DEFAULT_ELEMENT_LIMIT: usize = 50;
/// Default number of links listed by `get_links`.
const DEFAULT_LINK_LIMIT: usize = 200;
/// Characters of element text shown in a listing.
const ELEMENT_TEXT_CHARS: usize = 100;

/// The outcome of one tool call: text for the model, and whether the call
/// failed (`isError` in the MCP result).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolOutput {
    /// Text shown to the model.
    pub text: String,
    /// `true` when the tool could not do what was asked. The text says why.
    pub is_error: bool,
}

impl ToolOutput {
    fn ok(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: false,
        }
    }

    fn error(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: true,
        }
    }

    /// The MCP `CallToolResult` JSON for this output.
    pub fn to_json(&self) -> Value {
        json!({
            "content": [{ "type": "text", "text": self.text }],
            "isError": self.is_error,
        })
    }
}

/// Why a `tools/call` could not be dispatched at all.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CallError {
    /// No tool has this name; reported as a JSON-RPC invalid-params error.
    UnknownTool(String),
}

/// JSON schema for an element target: exactly one of `selector`, `text`, or
/// `node_id`, plus an optional `index` among several matches.
fn target_properties(action: &str) -> Value {
    json!({
        "selector": {
            "type": "string",
            "description": format!(
                "CSS selector of the element to {action}. Supported: tag names, *, #id, .class, \
                 compound selectors like a.nav, and comma lists. No combinators or attribute \
                 selectors."
            ),
        },
        "text": {
            "type": "string",
            "description": format!(
                "Visible text of the element to {action}, such as a link or button label. \
                 Case-insensitive; exact matches win over partial ones."
            ),
        },
        "node_id": {
            "type": "integer",
            "minimum": 0,
            "description": "A node id reported as [node N] by find_elements, get_links, or a \
                            previous call. Valid until the next navigation.",
        },
        "index": {
            "type": "integer",
            "minimum": 0,
            "default": 0,
            "description": "Which match to use when the selector or text matches several \
                            elements (0 = first).",
        },
    })
}

/// The tool definitions for `tools/list`, each with `name`, `title`,
/// `description`, `inputSchema`, and `annotations`.
pub fn definitions() -> Vec<Value> {
    let read_only = json!({ "readOnlyHint": true, "openWorldHint": false });
    let navigation =
        json!({ "readOnlyHint": false, "destructiveHint": false, "openWorldHint": true });
    let empty = json!({ "type": "object", "properties": {}, "additionalProperties": false });
    let click_properties = target_properties("click");
    let mut type_properties = target_properties("type into");
    let type_map = type_properties
        .as_object_mut()
        .expect("target properties are an object");
    type_map.insert(
        "value".into(),
        json!({ "type": "string",
                "description": "The text to type. A newline presses Enter." }),
    );
    type_map.insert(
        "submit".into(),
        json!({ "type": "boolean", "default": false,
                "description": "Press Enter after typing, which submits the field's form." }),
    );
    let mut html_properties = target_properties("serialize");
    html_properties
        .as_object_mut()
        .expect("target properties are an object")
        .insert(
            "max_chars".into(),
            json!({ "type": "integer", "minimum": 1, "default": DEFAULT_HTML_CHARS,
                    "description": "Cut the HTML after this many characters." }),
        );
    vec![
        json!({
            "name": "navigate",
            "title": "Open a page",
            "description": "Load a URL in the browser, run its scripts, and return the final \
                            URL, title, script errors, and the start of the page text. Accepts \
                            full URLs (https://..., byui://welcome) or what you would type in an \
                            address bar (example.com).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "The address to open." }
                },
                "required": ["url"],
                "additionalProperties": false,
            },
            "annotations": navigation,
        }),
        json!({
            "name": "go_back",
            "title": "Go back",
            "description": "Go back one page in history and load it again.",
            "inputSchema": empty,
            "annotations": navigation,
        }),
        json!({
            "name": "go_forward",
            "title": "Go forward",
            "description": "Go forward one page in history and load it again.",
            "inputSchema": empty,
            "annotations": navigation,
        }),
        json!({
            "name": "reload",
            "title": "Reload",
            "description": "Load the current page again from the network and rerun its scripts.",
            "inputSchema": empty,
            "annotations": navigation,
        }),
        json!({
            "name": "get_page_info",
            "title": "Page info",
            "description": "Describe the current page: URL, title, history, and how many links \
                            and form controls it has.",
            "inputSchema": empty,
            "annotations": read_only,
        }),
        json!({
            "name": "get_page_text",
            "title": "Read page text",
            "description": "Return the visible text of the current page as Markdown-like plain \
                            text (one line per block, # headings, - list items). Long pages are \
                            returned in chunks; pass `offset` to read further.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "offset": { "type": "integer", "minimum": 0, "default": 0,
                                "description": "Character offset to start from." },
                    "max_chars": { "type": "integer", "minimum": 1, "default": DEFAULT_TEXT_CHARS,
                                   "description": "Most characters to return." },
                },
                "additionalProperties": false,
            },
            "annotations": read_only,
        }),
        json!({
            "name": "get_html",
            "title": "Read HTML",
            "description": "Return the live HTML (after script changes) of one element, or of \
                            the whole document when no target is given.",
            "inputSchema": {
                "type": "object",
                "properties": html_properties,
                "additionalProperties": false,
            },
            "annotations": read_only,
        }),
        json!({
            "name": "find_elements",
            "title": "Find elements",
            "description": "List elements matching a CSS selector or visible text, each with \
                            its [node N] id, tag, key attributes, and text. Use \
                            selector \"input, select, textarea, button\" to see a page's form.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "selector": { "type": "string",
                                  "description": "CSS selector (tag, *, #id, .class, compound, \
                                                  comma lists; no combinators)." },
                    "text": { "type": "string",
                              "description": "Visible text to look for (case-insensitive)." },
                    "limit": { "type": "integer", "minimum": 1, "default": DEFAULT_ELEMENT_LIMIT,
                               "description": "Most elements to list." },
                },
                "additionalProperties": false,
            },
            "annotations": read_only,
        }),
        json!({
            "name": "get_links",
            "title": "List links",
            "description": "List the links on the current page with their text and absolute \
                            URLs.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "contains": { "type": "string",
                                  "description": "Only links whose text or URL contains this \
                                                  (case-insensitive)." },
                    "limit": { "type": "integer", "minimum": 1, "default": DEFAULT_LINK_LIMIT,
                               "description": "Most links to list." },
                },
                "additionalProperties": false,
            },
            "annotations": read_only,
        }),
        json!({
            "name": "click",
            "title": "Click an element",
            "description": "Click an element chosen by selector, visible text, or node_id. Runs \
                            the page's click listeners and follows links unless a listener \
                            called preventDefault().",
            "inputSchema": {
                "type": "object",
                "properties": click_properties,
                "additionalProperties": false,
            },
            "annotations": navigation,
        }),
        json!({
            "name": "type_text",
            "title": "Type into a field",
            "description": "Focus a text field chosen by selector, visible text, or node_id (or \
                            use the focused element when none is given) and type text key by \
                            key, as a user would; page key and input listeners run. Set submit \
                            to press Enter afterwards, which submits a search form.",
            "inputSchema": {
                "type": "object",
                "properties": type_properties,
                "required": ["value"],
                "additionalProperties": false,
            },
            "annotations": navigation,
        }),
        json!({
            "name": "press_key",
            "title": "Press a key",
            "description": "Press one key in the page, such as Enter, Tab, Escape, Backspace, \
                            ArrowDown, or a character, optionally with modifiers. The key goes \
                            to the focused element and runs its default action (Enter submits \
                            forms and follows focused links; Tab moves focus).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "key": { "type": "string",
                             "description": "A KeyboardEvent.key value: Enter, Tab, Escape, \
                                             Backspace, Delete, ArrowLeft, Home, a, ..." },
                    "modifiers": {
                        "type": "array",
                        "items": { "type": "string", "enum": ["ctrl", "shift", "alt", "meta"] },
                        "description": "Modifier keys held during the press.",
                    },
                },
                "required": ["key"],
                "additionalProperties": false,
            },
            "annotations": navigation,
        }),
        json!({
            "name": "evaluate_js",
            "title": "Run JavaScript",
            "description": "Run JavaScript in the current page and return the completion value \
                            of the last statement as a string. Wrap objects in JSON.stringify(...) \
                            to see their contents. The engine is still growing, so some newer \
                            language features and Web APIs may be missing.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "script": { "type": "string", "description": "JavaScript source to run." }
                },
                "required": ["script"],
                "additionalProperties": false,
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": false,
                             "openWorldHint": true },
        }),
        json!({
            "name": "get_console",
            "title": "Read console",
            "description": "Return console.log/warn/error output, alert() messages, and script \
                            errors from the pages opened so far, oldest first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "clear": { "type": "boolean", "default": false,
                               "description": "Forget the returned messages afterwards." }
                },
                "additionalProperties": false,
            },
            "annotations": read_only,
        }),
    ]
}

/// Runs the tool `name` with `arguments` (the `tools/call` `arguments`
/// object, or `null`).
pub fn call(
    backend: &mut impl BrowserBackend,
    name: &str,
    arguments: &Value,
) -> Result<ToolOutput, CallError> {
    let empty = Map::new();
    let arguments = match arguments {
        Value::Object(map) => map,
        Value::Null => &empty,
        _ => return Ok(ToolOutput::error("tool arguments must be a JSON object")),
    };
    let result = match name {
        "navigate" => string_argument(arguments, "url")
            .and_then(|url| backend.navigate(&url).map_err(|e| e.to_string()))
            .and_then(|page| describe_navigation(backend, &page)),
        "go_back" => backend
            .go_back()
            .map_err(|e| e.to_string())
            .and_then(|page| describe_navigation(backend, &page)),
        "go_forward" => backend
            .go_forward()
            .map_err(|e| e.to_string())
            .and_then(|page| describe_navigation(backend, &page)),
        "reload" => backend
            .reload()
            .map_err(|e| e.to_string())
            .and_then(|page| describe_navigation(backend, &page)),
        "get_page_info" => page_info(backend),
        "get_page_text" => page_text(backend, arguments),
        "get_html" => get_html(backend, arguments),
        "find_elements" => find_elements(backend, arguments),
        "get_links" => get_links(backend, arguments),
        "click" => click(backend, arguments),
        "type_text" => type_text(backend, arguments),
        "press_key" => press_key(backend, arguments),
        "evaluate_js" => string_argument(arguments, "script")
            .and_then(|script| backend.evaluate(&script).map_err(|e| e.to_string())),
        "get_console" => Ok(console(backend, arguments)),
        _ => return Err(CallError::UnknownTool(name.to_owned())),
    };
    Ok(match result {
        Ok(text) => ToolOutput::ok(text),
        Err(message) => ToolOutput::error(message),
    })
}

fn string_argument(arguments: &Map<String, Value>, name: &str) -> Result<String, String> {
    match arguments.get(name) {
        Some(Value::String(value)) => Ok(value.clone()),
        Some(_) => Err(format!("`{name}` must be a string")),
        None => Err(format!("missing required argument `{name}`")),
    }
}

fn optional_string(arguments: &Map<String, Value>, name: &str) -> Result<Option<String>, String> {
    match arguments.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(format!("`{name}` must be a string")),
    }
}

fn optional_count(
    arguments: &Map<String, Value>,
    name: &str,
    default: usize,
) -> Result<usize, String> {
    match arguments.get(name) {
        None | Some(Value::Null) => Ok(default),
        Some(value) => value
            .as_u64()
            .and_then(|count| usize::try_from(count).ok())
            .ok_or_else(|| format!("`{name}` must be a non-negative integer")),
    }
}

fn optional_bool(arguments: &Map<String, Value>, name: &str) -> Result<bool, String> {
    match arguments.get(name) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(format!("`{name}` must be a boolean")),
    }
}

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

fn describe_navigation(
    backend: &impl BrowserBackend,
    page: &PageSummary,
) -> Result<String, String> {
    let document = backend.document().map_err(|e| e.to_string())?;
    let mut text = format!("Opened {}\n", page.url);
    text += &format!(
        "Title: {}\n",
        dom::title(&document).unwrap_or_else(|| "(none)".into())
    );
    text += &format!(
        "The page has {} and {}.\n",
        plural(
            dom::links(&document, Some(&page.url)).len(),
            "link",
            "links"
        ),
        plural(
            dom::form_controls(&document).len(),
            "form control",
            "form controls"
        ),
    );
    if !page.script_errors.is_empty() {
        text += &format!("Script errors ({}):\n", page.script_errors.len());
        for error in &page.script_errors {
            text += &format!("- {error}\n");
        }
    }
    let body = dom::readable_text(&document);
    let (preview, cut) = dom::truncate(&body, PREVIEW_CHARS);
    text += "\nPage text";
    if cut {
        text += &format!(
            " (first {PREVIEW_CHARS} of {} characters; use get_page_text for more)",
            body.chars().count()
        );
    }
    text += ":\n";
    text += if preview.is_empty() {
        "(no visible text)"
    } else {
        preview
    };
    Ok(text)
}

fn page_info(backend: &impl BrowserBackend) -> Result<String, String> {
    let url = backend
        .current_url()
        .ok_or_else(|| "no page is open; call the `navigate` tool first".to_owned())?;
    let document = backend.document().map_err(|e| e.to_string())?;
    Ok(format!(
        "URL: {url}\nTitle: {}\nLinks: {}\nForm controls: {}\nText length: {} characters",
        dom::title(&document).unwrap_or_else(|| "(none)".into()),
        dom::links(&document, Some(&url)).len(),
        dom::form_controls(&document).len(),
        dom::readable_text(&document).chars().count(),
    ))
}

fn page_text(
    backend: &impl BrowserBackend,
    arguments: &Map<String, Value>,
) -> Result<String, String> {
    let offset = optional_count(arguments, "offset", 0)?;
    let max_chars = optional_count(arguments, "max_chars", DEFAULT_TEXT_CHARS)?.max(1);
    let document = backend.document().map_err(|e| e.to_string())?;
    let text = dom::readable_text(&document);
    let total = text.chars().count();
    if total == 0 {
        return Ok("(the page has no visible text)".into());
    }
    if offset >= total {
        return Err(format!(
            "offset {offset} is past the end of the text ({total} characters)"
        ));
    }
    let start = text
        .char_indices()
        .nth(offset)
        .map_or(text.len(), |(i, _)| i);
    let (chunk, cut) = dom::truncate(&text[start..], max_chars);
    let mut output = chunk.to_owned();
    if cut || offset > 0 {
        let end = offset + chunk.chars().count();
        output += &format!("\n\n[characters {offset}–{end} of {total}");
        if cut {
            output += &format!("; call again with offset {end} for more");
        }
        output += "]";
    }
    Ok(output)
}

/// Resolves the element a tool should act on from `selector`, `text`, or
/// `node_id`, plus `index`.
fn target(document: &HTMLDocument, arguments: &Map<String, Value>) -> Result<NodeID, String> {
    let selector = optional_string(arguments, "selector")?;
    let text = optional_string(arguments, "text")?;
    let node_id = match arguments.get("node_id") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_u64()
                .and_then(|id| usize::try_from(id).ok())
                .ok_or("`node_id` must be a non-negative integer")?,
        ),
    };
    let index = optional_count(arguments, "index", 0)?;
    let given = [selector.is_some(), text.is_some(), node_id.is_some()]
        .iter()
        .filter(|given| **given)
        .count();
    if given != 1 {
        return Err("give exactly one of `selector`, `text`, or `node_id`".into());
    }
    if let Some(id) = node_id {
        let node = NodeID::new(id);
        if dom::element(document, node).is_none() || !dom::is_connected(document, node) {
            return Err(format!(
                "node {id} is not an element on the current page; node ids change after \
                 navigation, so list elements again"
            ));
        }
        return Ok(node);
    }
    let (matches, description) = match (selector, text) {
        (Some(selector), _) => (dom::select(document, &selector)?, format!("{selector:?}")),
        (_, Some(text)) => (dom::find_by_text(document, &text), format!("text {text:?}")),
        _ => unreachable!("exactly one target was given"),
    };
    match matches.get(index) {
        Some(node) => Ok(*node),
        None if matches.is_empty() => Err(format!("no element matches {description}")),
        None => Err(format!(
            "index {index} is out of range: {description} matches {}",
            plural(matches.len(), "element", "elements")
        )),
    }
}

fn get_html(
    backend: &impl BrowserBackend,
    arguments: &Map<String, Value>,
) -> Result<String, String> {
    let max_chars = optional_count(arguments, "max_chars", DEFAULT_HTML_CHARS)?.max(1);
    let document = backend.document().map_err(|e| e.to_string())?;
    let has_target = ["selector", "text", "node_id"]
        .iter()
        .any(|name| arguments.get(*name).is_some_and(|value| !value.is_null()));
    let markup = if has_target {
        let node = target(&document, arguments)?;
        document
            .outer_html(node)
            .ok_or_else(|| format!("node {} has no HTML", node.get()))?
    } else {
        document.inner_html()
    };
    let total = markup.chars().count();
    let (chunk, cut) = dom::truncate(&markup, max_chars);
    let mut output = chunk.to_owned();
    if cut {
        output += &format!("\n\n[truncated: showing {max_chars} of {total} characters]");
    }
    Ok(output)
}

fn find_elements(
    backend: &impl BrowserBackend,
    arguments: &Map<String, Value>,
) -> Result<String, String> {
    let limit = optional_count(arguments, "limit", DEFAULT_ELEMENT_LIMIT)?.max(1);
    let document = backend.document().map_err(|e| e.to_string())?;
    let matches = match (
        optional_string(arguments, "selector")?,
        optional_string(arguments, "text")?,
    ) {
        (Some(selector), None) => dom::select(&document, &selector)?,
        (None, Some(text)) => dom::find_by_text(&document, &text),
        _ => return Err("give exactly one of `selector` or `text`".into()),
    };
    if matches.is_empty() {
        return Ok("No elements match.".into());
    }
    let mut output = format!("{} found", plural(matches.len(), "element", "elements"));
    if matches.len() > limit {
        output += &format!(", showing the first {limit}");
    }
    output += ":\n";
    for node in matches.iter().take(limit) {
        if let Some(summary) = dom::summarize(&document, *node, ELEMENT_TEXT_CHARS) {
            output += &format!("{summary}\n");
        }
    }
    Ok(output.trim_end().to_owned())
}

fn get_links(
    backend: &impl BrowserBackend,
    arguments: &Map<String, Value>,
) -> Result<String, String> {
    let limit = optional_count(arguments, "limit", DEFAULT_LINK_LIMIT)?.max(1);
    let filter = optional_string(arguments, "contains")?.map(|text| text.to_lowercase());
    let document = backend.document().map_err(|e| e.to_string())?;
    let url = backend.current_url();
    let links: Vec<dom::Link> = dom::links(&document, url.as_deref())
        .into_iter()
        .filter(|link| {
            filter.as_ref().is_none_or(|filter| {
                link.text.to_lowercase().contains(filter)
                    || link.href.to_lowercase().contains(filter)
            })
        })
        .collect();
    if links.is_empty() {
        return Ok("No links found.".into());
    }
    let mut output = plural(links.len(), "link", "links");
    if links.len() > limit {
        output += &format!(", showing the first {limit}");
    }
    output += ":\n";
    for link in links.iter().take(limit) {
        let (text, cut) = dom::truncate(&link.text, ELEMENT_TEXT_CHARS);
        let text = if text.is_empty() { "(no text)" } else { text };
        let ellipsis = if cut { "…" } else { "" };
        output += &format!(
            "[node {}] {text}{ellipsis} -> {}\n",
            link.node_id, link.href
        );
    }
    Ok(output.trim_end().to_owned())
}

fn click(
    backend: &mut impl BrowserBackend,
    arguments: &Map<String, Value>,
) -> Result<String, String> {
    let document = backend.document().map_err(|e| e.to_string())?;
    let node = target(&document, arguments)?;
    let described = dom::summarize(&document, node, ELEMENT_TEXT_CHARS).map_or_else(
        || format!("node {}", node.get()),
        |summary| summary.to_string(),
    );
    match backend.click(node).map_err(|e| e.to_string())? {
        ClickOutcome::Navigated(page) => Ok(format!(
            "Clicked {described}\n\n{}",
            describe_navigation(backend, &page)?
        )),
        ClickOutcome::Handled { default_allowed } => {
            let after = backend.document().map_err(|e| e.to_string())?;
            let mut output = format!("Clicked {described}\n");
            if !default_allowed {
                output += "A listener called preventDefault().\n";
            }
            output += if after == document {
                "The page did not change."
            } else {
                "The page content changed; read it again to see the result."
            };
            Ok(output)
        }
    }
}

fn type_text(
    backend: &mut impl BrowserBackend,
    arguments: &Map<String, Value>,
) -> Result<String, String> {
    let mut value = string_argument(arguments, "value")?;
    if optional_bool(arguments, "submit").unwrap_or(false) {
        value.push('\n');
    }
    let has_target = ["selector", "text", "node_id"]
        .iter()
        .any(|name| arguments.get(*name).is_some_and(|value| !value.is_null()));
    let document = backend.document().map_err(|e| e.to_string())?;
    let node = if has_target {
        Some(target(&document, arguments)?)
    } else {
        None
    };
    let described = node.map_or_else(
        || "the focused element".to_owned(),
        |node| {
            dom::summarize(&document, node, ELEMENT_TEXT_CHARS).map_or_else(
                || format!("node {}", node.get()),
                |summary| summary.to_string(),
            )
        },
    );
    let outcome = backend.type_text(node, &value).map_err(|e| e.to_string())?;
    describe_key_outcome(
        backend,
        &format!("Typed into {described}"),
        &document,
        outcome,
    )
}

fn press_key(
    backend: &mut impl BrowserBackend,
    arguments: &Map<String, Value>,
) -> Result<String, String> {
    let key = string_argument(arguments, "key")?;
    let mut modifiers = browser::KeyModifiers::default();
    match arguments.get("modifiers") {
        None | Some(Value::Null) => {}
        Some(Value::Array(names)) => {
            for name in names {
                match name.as_str() {
                    Some("ctrl") => modifiers.ctrl = true,
                    Some("shift") => modifiers.shift = true,
                    Some("alt") => modifiers.alt = true,
                    Some("meta") => modifiers.meta = true,
                    _ => return Err("`modifiers` entries must be ctrl, shift, alt, or meta".into()),
                }
            }
        }
        Some(_) => return Err("`modifiers` must be an array".into()),
    }
    let document = backend.document().map_err(|e| e.to_string())?;
    let outcome = backend
        .press_key(&key, modifiers)
        .map_err(|e| e.to_string())?;
    describe_key_outcome(backend, &format!("Pressed {key}"), &document, outcome)
}

/// Describes what a typing or key tool call did.
fn describe_key_outcome(
    backend: &mut impl BrowserBackend,
    action: &str,
    before: &HTMLDocument,
    outcome: ClickOutcome,
) -> Result<String, String> {
    match outcome {
        ClickOutcome::Navigated(page) => Ok(format!(
            "{action}\n\n{}",
            describe_navigation(backend, &page)?
        )),
        ClickOutcome::Handled { default_allowed } => {
            let after = backend.document().map_err(|e| e.to_string())?;
            let mut output = format!("{action}\n");
            if !default_allowed {
                output += "A keydown listener called preventDefault().\n";
            }
            output += if after == *before {
                "The page structure did not change; field values can be read with evaluate_js."
            } else {
                "The page content changed; read it again to see the result."
            };
            Ok(output)
        }
    }
}

fn console(backend: &mut impl BrowserBackend, arguments: &Map<String, Value>) -> String {
    let clear = optional_bool(arguments, "clear").unwrap_or(false);
    let entries = backend.console(clear);
    if entries.is_empty() {
        return "The console is empty.".into();
    }
    entries
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}
