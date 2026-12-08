//! End-to-end tests: JSON-RPC messages in, tool results out, against a
//! headless browser loading pages from a local HTTP server.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use mcp::{HeadlessBrowser, HeadlessOptions, McpServer};
use serde_json::{Value, json};

/// Serves `pages` (path → HTML) on a random local port until the test ends.
/// Unknown paths answer 404. Returns the base URL, such as
/// `http://127.0.0.1:1234`.
fn serve(pages: &[(&str, &str)]) -> String {
    let pages: Arc<HashMap<String, String>> = Arc::new(
        pages
            .iter()
            .map(|(path, body)| ((*path).to_owned(), (*body).to_owned()))
            .collect(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let pages = Arc::clone(&pages);
            thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).is_err() {
                    return;
                }
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|read| read > 2) {
                    line.clear();
                }
                let path = request_line.split_whitespace().nth(1).unwrap_or("/");
                let path = path.split('?').next().unwrap_or(path);
                let (status, body) = match pages.get(path) {
                    Some(body) => ("200 OK", body.as_str()),
                    None => ("404 Not Found", "<h1>Not found</h1>"),
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
                let mut rest = [0u8; 64];
                let _ = stream.read(&mut rest);
            });
        }
    });
    base
}

const HOME: &str = r#"<!doctype html>
<html><head><title>Test Home</title></head>
<body>
  <h1>Welcome home</h1>
  <p id="status">Waiting</p>
  <a id="about" href="/about">About us</a>
  <a id="blocked" href="/about">Blocked link</a>
  <button id="go">Press me</button>
  <form><input name="q" placeholder="Search"><button type="submit">Search</button></form>
  <script>
    console.log('home loaded');
    document.getElementById('go').addEventListener('click', function () {
      document.getElementById('status').textContent = 'Pressed';
      console.warn('button pressed');
    });
    document.getElementById('blocked').addEventListener('click', function (event) {
      event.preventDefault();
    });
  </script>
</body></html>"#;

const ABOUT: &str = r#"<html><head><title>About</title></head>
<body><h1>About this site</h1><p>Made for tests.</p><a href="/">Home</a></body></html>"#;

const REDIRECTS: &str = r#"<html><body><p>Moving...</p>
<script>window.location.href = '/about';</script></body></html>"#;

const BROKEN: &str = r#"<html><head><title>Broken</title></head><body><p>Still here</p>
<script>alert('hello'); throw new Error('boom');</script></body></html>"#;

struct Client {
    server: McpServer<HeadlessBrowser>,
    next_id: u64,
}

impl Client {
    fn new() -> Self {
        let options = HeadlessOptions {
            load_timeout: Duration::from_secs(20),
            ..HeadlessOptions::default()
        };
        Self {
            server: McpServer::new(HeadlessBrowser::new(options).unwrap()),
            next_id: 1,
        }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let reply = self
            .server
            .handle_message(&message.to_string())
            .expect("requests get a reply");
        let reply: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(reply["id"], id);
        reply
    }

    /// Calls a tool and returns its text and `isError`.
    fn call(&mut self, name: &str, arguments: Value) -> (String, bool) {
        let reply = self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        let result = &reply["result"];
        (
            result["content"][0]["text"].as_str().unwrap().to_owned(),
            result["isError"].as_bool().unwrap(),
        )
    }

    fn ok(&mut self, name: &str, arguments: Value) -> String {
        let (text, is_error) = self.call(name, arguments);
        assert!(!is_error, "{name} failed: {text}");
        text
    }
}

#[test]
fn initialize_negotiates_the_protocol_version() {
    let mut client = Client::new();
    let reply = client.request(
        "initialize",
        json!({ "protocolVersion": "2024-11-05", "capabilities": {},
                "clientInfo": { "name": "test", "version": "1" } }),
    );
    assert_eq!(reply["result"]["protocolVersion"], "2024-11-05");
    assert_eq!(reply["result"]["serverInfo"]["name"], "byui-browser");
    assert!(reply["result"]["capabilities"]["tools"].is_object());

    let reply = client.request("initialize", json!({ "protocolVersion": "1999-01-01" }));
    assert_eq!(
        reply["result"]["protocolVersion"],
        mcp::server::SUPPORTED_PROTOCOL_VERSIONS[0]
    );
}

#[test]
fn tools_list_describes_every_tool() {
    let mut client = Client::new();
    let reply = client.request("tools/list", json!({}));
    let tools = reply["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    for expected in [
        "navigate",
        "go_back",
        "go_forward",
        "reload",
        "get_page_info",
        "get_page_text",
        "get_html",
        "find_elements",
        "get_links",
        "click",
        "type_text",
        "press_key",
        "evaluate_js",
        "get_console",
    ] {
        assert!(names.contains(&expected), "missing tool {expected}");
    }
    for tool in tools {
        assert_eq!(tool["inputSchema"]["type"], "object", "{}", tool["name"]);
        assert!(tool["description"].as_str().is_some_and(|d| !d.is_empty()));
    }
}

#[test]
fn protocol_errors_and_notifications() {
    let mut client = Client::new();
    let server = &mut client.server;
    assert_eq!(
        server.handle_message(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#),
        None
    );
    let reply: Value = serde_json::from_str(&server.handle_message("{oops").unwrap()).unwrap();
    assert_eq!(reply["error"]["code"], mcp::server::PARSE_ERROR);
    assert_eq!(reply["id"], Value::Null);

    let reply: Value = serde_json::from_str(
        &server
            .handle_message(r#"{"jsonrpc":"2.0","id":"a","method":"nope"}"#)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(reply["error"]["code"], mcp::server::METHOD_NOT_FOUND);
    assert_eq!(reply["id"], "a");

    let reply: Value = serde_json::from_str(
        &server
            .handle_message(
                r#"[{"jsonrpc":"2.0","id":1,"method":"ping"},
                    {"jsonrpc":"2.0","method":"notifications/cancelled"},
                    {"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"missing"}}]"#,
            )
            .unwrap(),
    )
    .unwrap();
    let replies = reply.as_array().unwrap();
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0]["result"], json!({}));
    assert_eq!(replies[1]["error"]["code"], mcp::server::INVALID_PARAMS);
}

#[test]
fn serve_answers_one_line_per_request() {
    let mut client = Client::new();
    let input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
        "\n\n",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"get_console"}}"#,
        "\n"
    );
    let mut output = Vec::new();
    client.server.serve(input.as_bytes(), &mut output).unwrap();
    let lines: Vec<Value> = String::from_utf8(output)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(
        lines[1]["result"]["content"][0]["text"],
        "The console is empty."
    );
}

#[test]
fn tools_need_an_open_page() {
    let mut client = Client::new();
    let (text, is_error) = client.call("get_page_text", json!({}));
    assert!(is_error);
    assert!(text.contains("navigate"), "{text}");
    let (_, is_error) = client.call("navigate", json!({}));
    assert!(is_error);
}

#[test]
fn browses_reads_and_clicks_through_a_site() {
    let base = serve(&[("/", HOME), ("/about", ABOUT)]);
    let mut client = Client::new();

    let opened = client.ok("navigate", json!({ "url": format!("{base}/") }));
    assert!(opened.contains("Title: Test Home"), "{opened}");
    assert!(opened.contains("# Welcome home"), "{opened}");
    assert!(opened.contains("2 links and 3 form controls"), "{opened}");

    let links = client.ok("get_links", json!({}));
    assert!(
        links.contains(&format!("About us -> {base}/about")),
        "{links}"
    );
    let filtered = client.ok("get_links", json!({ "contains": "blocked" }));
    assert!(filtered.starts_with("1 link:"), "{filtered}");

    let form = client.ok(
        "find_elements",
        json!({ "selector": "input, select, textarea, button" }),
    );
    assert!(
        form.contains("<input name=\"q\" placeholder=\"Search\">"),
        "{form}"
    );

    // A listener changes the DOM without navigating.
    let clicked = client.ok("click", json!({ "selector": "#go" }));
    assert!(clicked.contains("The page content changed"), "{clicked}");
    let status = client.ok("get_html", json!({ "selector": "#status" }));
    assert_eq!(status, r#"<p id="status">Pressed</p>"#);

    // preventDefault() keeps a link from navigating.
    let blocked = client.ok("click", json!({ "text": "Blocked link" }));
    assert!(blocked.contains("preventDefault"), "{blocked}");
    assert!(
        client
            .ok("get_page_info", json!({}))
            .contains("Title: Test Home")
    );

    // A plain link is followed, and history works both ways.
    let followed = client.ok("click", json!({ "text": "about us" }));
    assert!(
        followed.contains(&format!("Opened {base}/about")),
        "{followed}"
    );
    assert!(followed.contains("About this site"), "{followed}");
    let back = client.ok("go_back", json!({}));
    assert!(back.contains("Title: Test Home"), "{back}");
    let forward = client.ok("go_forward", json!({}));
    assert!(forward.contains("Title: About"), "{forward}");
    let (_, is_error) = client.call("go_forward", json!({}));
    assert!(is_error);

    let console = client.ok("get_console", json!({ "clear": true }));
    assert!(console.contains("[log] home loaded"), "{console}");
    assert!(console.contains("[warn] button pressed"), "{console}");
    assert_eq!(client.ok("get_console", json!({})), "The console is empty.");
}

#[test]
fn element_targets_are_validated() {
    let base = serve(&[("/", HOME)]);
    let mut client = Client::new();
    client.ok("navigate", json!({ "url": format!("{base}/") }));

    let (text, is_error) = client.call("click", json!({}));
    assert!(is_error && text.contains("exactly one"), "{text}");
    let (text, is_error) = client.call("click", json!({ "selector": "a", "index": 5 }));
    assert!(is_error && text.contains("matches 2 elements"), "{text}");
    let (text, is_error) = client.call("click", json!({ "node_id": 999_999 }));
    assert!(is_error && text.contains("not an element"), "{text}");
    let (text, is_error) = client.call("find_elements", json!({ "selector": "body > p" }));
    assert!(is_error && text.contains("selector"), "{text}");

    // Node ids from a listing can be clicked directly.
    let listing = client.ok("find_elements", json!({ "text": "Press me" }));
    let node: u64 = listing
        .split("[node ")
        .nth(1)
        .and_then(|rest| rest.split(']').next())
        .and_then(|id| id.parse().ok())
        .unwrap();
    let clicked = client.ok("click", json!({ "node_id": node }));
    assert!(clicked.contains("<button id=\"go\">"), "{clicked}");
}

#[test]
fn typing_into_a_search_field_and_submitting_navigates() {
    let results = "<html><head><title>Results</title></head><body>Results page</body></html>";
    let search = "<html><head><title>Search</title></head><body>\
         <form action='/results'><input id='q' name='q'><input type='submit' name='go' \
         value='Search'></form></body></html>";
    let base = serve(&[("/", search), ("/results", results)]);
    let mut client = Client::new();
    client.ok("navigate", json!({ "url": format!("{base}/") }));
    let typed = client.ok("type_text", json!({ "selector": "#q", "value": "rust" }));
    assert!(typed.starts_with("Typed into"), "{typed}");
    assert_eq!(
        client.ok(
            "evaluate_js",
            json!({ "script": "document.getElementById('q').value" })
        ),
        "rust"
    );
    let submitted = client.ok("press_key", json!({ "key": "Enter" }));
    assert!(
        submitted.contains("results?q=rust&go=Search"),
        "{submitted}"
    );
    assert!(submitted.contains("Title: Results"), "{submitted}");
    let (_, is_error) = client.call("press_key", json!({ "key": "a", "modifiers": ["hyper"] }));
    assert!(is_error);
}

#[test]
fn page_text_is_paginated() {
    let base = serve(&[("/", HOME)]);
    let mut client = Client::new();
    client.ok("navigate", json!({ "url": format!("{base}/") }));
    let first = client.ok("get_page_text", json!({ "max_chars": 10 }));
    assert!(first.starts_with("# Welcome "), "{first}");
    assert!(first.contains("call again with offset 10"), "{first}");
    let next = client.ok("get_page_text", json!({ "offset": 10, "max_chars": 4 }));
    assert!(next.starts_with("home"), "{next}");
    let (_, is_error) = client.call("get_page_text", json!({ "offset": 100_000 }));
    assert!(is_error);
}

#[test]
fn scripts_can_be_evaluated_and_can_navigate() {
    let base = serve(&[("/", HOME), ("/about", ABOUT)]);
    let mut client = Client::new();
    client.ok("navigate", json!({ "url": format!("{base}/") }));

    assert_eq!(client.ok("evaluate_js", json!({ "script": "6 * 7" })), "42");
    assert_eq!(
        client.ok(
            "evaluate_js",
            json!({ "script": "document.getElementById('status').textContent" })
        ),
        "Waiting"
    );
    let (text, is_error) = client.call("evaluate_js", json!({ "script": "throw new Error('x')" }));
    assert!(is_error && text.contains("script error"), "{text}");

    let moved = client.ok(
        "evaluate_js",
        json!({ "script": "location.href = '/about'; 'moving'" }),
    );
    assert!(
        moved.contains(&format!("navigated to {base}/about")),
        "{moved}"
    );
    assert!(
        client
            .ok("get_page_info", json!({}))
            .contains("Title: About")
    );
}

#[test]
fn load_time_script_navigation_is_followed() {
    let base = serve(&[("/redirect", REDIRECTS), ("/about", ABOUT)]);
    let mut client = Client::new();
    let opened = client.ok("navigate", json!({ "url": format!("{base}/redirect") }));
    assert!(opened.contains(&format!("Opened {base}/about")), "{opened}");
    // The redirecting page replaced itself in history.
    let (_, is_error) = client.call("go_back", json!({}));
    assert!(is_error);
}

#[test]
fn script_errors_alerts_and_failed_loads_are_reported() {
    let base = serve(&[("/broken", BROKEN)]);
    let mut client = Client::new();
    let opened = client.ok("navigate", json!({ "url": format!("{base}/broken") }));
    assert!(opened.contains("Script errors (1)"), "{opened}");
    assert!(opened.contains("Still here"), "{opened}");
    let console = client.ok("get_console", json!({}));
    assert!(console.contains("[alert] hello"), "{console}");
    assert!(console.contains("[error]"), "{console}");

    let (text, is_error) = client.call("navigate", json!({ "url": format!("{base}/missing") }));
    assert!(is_error && text.contains("404"), "{text}");
    // The previous page is still open.
    assert!(
        client
            .ok("get_page_info", json!({}))
            .contains("Title: Broken")
    );
}

#[test]
fn script_redirect_loops_stop() {
    let looping = r#"<html><body><script>location.href = '/b';</script></body></html>"#;
    let back = r#"<html><body><script>location.href = '/a';</script></body></html>"#;
    let base = serve(&[("/a", looping), ("/b", back)]);
    let mut client = Client::new();
    let (text, is_error) = client.call("navigate", json!({ "url": format!("{base}/a") }));
    assert!(is_error && text.contains("redirect in a loop"), "{text}");
    // The last page that opened is the current one, so tools still work.
    let info = client.ok("get_page_info", json!({}));
    assert!(info.starts_with(&format!("URL: {base}/")), "{info}");
}

const TIMED: &str = r#"<html><head><title>Timed</title></head><body>
<p id="status">start</p>
<script>
  setTimeout(function () {
    document.getElementById('status').textContent = 'first';
    setTimeout(function () { document.getElementById('status').textContent = 'second'; }, 20);
  }, 10);
  var ticks = 0;
  setInterval(function () { ticks++; }, 20);
  window.addEventListener('load', function () {
    var later = document.createElement('script');
    later.src = '/later.js';
    later.onload = function () { window.laterLoaded = true; };
    document.body.appendChild(later);
  });
</script></body></html>"#;

#[test]
fn the_page_event_loop_runs_after_load_and_between_tool_calls() {
    let base = serve(&[("/timed", TIMED), ("/later.js", "window.laterRan = 'yes';")]);
    let mut client = Client::new();
    client.ok("navigate", json!({ "url": format!("{base}/timed") }));
    // The timer chain and the script inserted by the load handler ran while
    // the page settled.
    assert_eq!(
        client.ok(
            "evaluate_js",
            json!({ "script": "document.getElementById('status').textContent" })
        ),
        "second"
    );
    assert_eq!(
        client.ok(
            "evaluate_js",
            json!({ "script": "window.laterRan + ':' + window.laterLoaded" })
        ),
        "yes:true"
    );
    // The interval keeps running: each tool call first runs what came due.
    let before: f64 = client
        .ok("evaluate_js", json!({ "script": "ticks" }))
        .parse()
        .unwrap();
    thread::sleep(Duration::from_millis(100));
    let after: f64 = client
        .ok("evaluate_js", json!({ "script": "ticks" }))
        .parse()
        .unwrap();
    assert!(after > before, "{before} -> {after}");
}
