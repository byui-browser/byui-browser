# mcp: let AI assistants use the browser

The browser can be driven by AI assistants over the
[Model Context Protocol](https://modelcontextprotocol.io). MCP clients such as
Claude Code, Claude Desktop, and VS Code launch the browser and can then open
pages, read them, click, and run JavaScript with the BYUI Browser engine.

There are two ways to run it. Both offer the same tools.

| | **Window** (`--mcp`) | **Headless** (`byui-browser-mcp`) |
| --- | --- | --- |
| What the assistant drives | The real browser window; you watch every page and click | A private engine instance with no window |
| Storage and sign-ins | Your own browser profile | In memory (or `--profile <dir>`) |
| Tab | Whichever tab you have selected | Its own single tab |
| Good for | Browsing together, demos, checking what the engine renders | Automation, tests, CI, machines without a display |

## Window mode

Every native shell (`browser-linux`, `byui-browser` on macOS,
`byui-browser-windows`) accepts `--mcp`:

```bash
cargo build --release -p browser-linux
claude mcp add byui-browser-window -- /path/to/byui-browser/target/release/browser-linux --mcp
```

The client starts the browser; the window opens, and the assistant's tool
calls act on the selected tab, just like your own clicks. The browser quits
when the client disconnects.

Things to know:

- The assistant uses **your profile**, including sites you are signed in to.
- If a page calls `alert()`, the dialog waits for you; the tool call fails
  after 30 seconds if you leave it open.
- If you switch tabs, the next tool call works on the tab you switched to.
- A minimized window may not run new pages' scripts until it is shown again,
  so tool calls can time out while it is minimized.
- Clicking a link through MCP follows it, just as a mouse click in the window
  does (Cmd/Ctrl-click and `target="_blank"` links open a new tab in the
  window).

## Headless mode

```bash
cargo build --release -p mcp
claude mcp add byui-browser -- /path/to/byui-browser/target/release/byui-browser-mcp
```

The headless server uses the same page loader and script host as the native
shells, but opens no window. Storage is in memory unless you pass
`--profile`, so an assistant's browsing never touches your own profile.

## Other clients

Add the server to the client's MCP configuration (for Claude Desktop,
`claude_desktop_config.json`). For window mode use the shell binary with
`"args": ["--mcp"]`:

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
| `type_text` | Focus a field chosen by `selector`, `text`, or `node_id` (or use the focused one) and type `value` key by key; `submit: true` presses Enter afterwards. |
| `press_key` | Press one key (`Enter`, `Tab`, `ArrowDown`, `a`, ...) with optional `modifiers`; Enter submits forms. |
| `evaluate_js` | Run JavaScript in the page and return the result. |
| `get_console` | Console output, `alert()` messages, and script errors. |

Elements can be addressed three ways: a CSS selector, the text a user reads on
them (`"Sign in"`), or the `node_id` from a previous listing. Node ids change
after every navigation.

## Headless options

```text
--timeout <seconds>    Longest time a page load may take. Default: 30.
--viewport <W>x<H>     Viewport size in CSS pixels. Default: 1280x800.
--profile <directory>  Keep site storage (localStorage) in this directory.
```

Logging options (`-v`, `--log-level`, `--log-file`) work like the other browser
binaries. Logs go to standard error, because standard output carries the
protocol.

## Limitations

- No screenshots or coordinate clicks yet, in either mode.
- Selectors are the engine's `querySelectorAll` subset: tag, `*`, `#id`,
  `.class`, compound selectors, and comma lists. No combinators or attribute
  selectors yet.
- Visibility comes from markup (`hidden`, `<script>`, `<head>`, ...); CSS such
  as `display: none` is not applied to `get_page_text`.
- Headless: `file:` URLs are not served. After each load the page's event
  loop (timers, `requestAnimationFrame` on a 16 ms cadence, and scripts the
  page inserts) runs until the page is idle or for at most one second. Later
  tool calls first run whatever came due since the previous call; nothing
  runs between tool calls, so an interval catches up in a burst instead of
  ticking in real time.
- Module scripts (`type="module"`) do not run.
- The engine is still growing, so some pages and scripts behave differently
  from other browsers.

## Design

`McpServer` (protocol) → `tools` (tool schemas and output) → `BrowserBackend`
(trait), with two implementations:

- `HeadlessBrowser` in this crate.
- `ShellBackend` in `platforms/shell/src/mcp_bridge.rs`. The MCP server runs
  on its own thread in the browser process. Navigation and history are sent
  to the UI thread as events and run like the toolbar actions; DOM reads,
  scripts, and clicks go straight to the selected tab's page session, the
  same one mouse clicks reach, so the window relays every change on screen.
