# mcp: let AI assistants use the browser

`byui-browser-mcp` is a [Model Context Protocol](https://modelcontextprotocol.io)
server. MCP clients such as Claude Code, Claude Desktop, and VS Code launch it
and can then open pages, read them, click, and run JavaScript with the BYUI
Browser engine.

The server runs the engine **headless**: it uses the same page loader and
script host as the native shells, but opens no window. Storage is in memory
unless you pass `--profile`, so an assistant's browsing never touches your
own profile.

## Build

```bash
cargo build --release -p mcp
```

The binary is `target/release/byui-browser-mcp`.

## Connect a client

### Claude Code

```bash
claude mcp add byui-browser -- /path/to/byui-browser/target/release/byui-browser-mcp
```

### Claude Desktop, VS Code, and other clients

Add the server to the client's MCP configuration (for Claude Desktop,
`claude_desktop_config.json`):

```json
{
  "mcpServers": {
    "byui-browser": {
      "command": "/path/to/byui-browser/target/release/byui-browser-mcp",
      "args": []
    }
  }
}
```

During development you can point the client at Cargo instead:
`"command": "cargo", "args": ["run", "-q", "-p", "mcp", "--manifest-path", "/path/to/byui-browser/Cargo.toml"]`.

## Tools

| Tool | What it does |
| ---- | ------------ |
| `navigate` | Open a URL (or `example.com`-style address); returns the final URL, title, script errors, and the start of the page text. |
| `go_back`, `go_forward`, `reload` | Move through history or load the page again. |
| `get_page_info` | URL, title, and counts of links and form controls. |
| `get_page_text` | Visible text as Markdown-like plain text, in chunks (`offset`, `max_chars`). |
| `get_html` | Live HTML of the document or of one element. |
| `find_elements` | Elements matching a CSS selector or visible text, each with a `[node N]` id. |
| `get_links` | Links with their text and absolute URLs, optionally filtered. |
| `click` | Click an element chosen by `selector`, `text`, or `node_id`; runs listeners and follows links. |
| `evaluate_js` | Run JavaScript in the page and return the result. |
| `get_console` | Console output, `alert()` messages, and script errors. |

Elements can be addressed three ways: a CSS selector, the text a user reads on
them (`"Sign in"`), or the `node_id` from a previous listing. Node ids change
after every navigation.

## Options

```text
--timeout <seconds>    Longest time a page load may take. Default: 30.
--viewport <W>x<H>     Viewport size in CSS pixels. Default: 1280x800.
--profile <directory>  Keep site storage (localStorage) in this directory.
```

Logging options (`-v`, `--log-level`, `--log-file`) work like the other browser
binaries. Logs go to standard error, because standard output carries the
protocol.

## Limitations

- No screenshots or coordinate clicks: the headless browser does not lay out
  or paint pages.
- Selectors are the engine's `querySelectorAll` subset: tag, `*`, `#id`,
  `.class`, compound selectors, and comma lists. No combinators or attribute
  selectors yet.
- Visibility comes from markup (`hidden`, `<script>`, `<head>`, ...); CSS such
  as `display: none` is not applied to `get_page_text`.
- `file:` URLs are not served.
- Timers run once after each load; intervals do not keep running between tool
  calls.
- The engine is still growing, so some pages and scripts behave differently
  from other browsers.

## Design

`McpServer` (protocol) → `tools` (tool schemas and output) → `BrowserBackend`
(trait) → `HeadlessBrowser` (implementation). A native shell can implement
`BrowserBackend` to let an assistant drive the window you are looking at; the
protocol and tools would not change.
