//! Document response policies enforced across HTTP loading and page execution.

use browser::{BrowserRuntime, Page, PageSession};
use net::Url;
use std::{
    collections::HashMap,
    io::{Read, Write},
    net::TcpListener,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

struct Reply {
    headers: String,
    body: String,
}

impl Reply {
    fn new(headers: &str, body: &str) -> Self {
        Self {
            headers: headers.into(),
            body: body.into(),
        }
    }
}

struct Server {
    base: Url,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Server {
    fn new(routes: impl FnOnce(&Url) -> HashMap<&'static str, Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let routes = routes(&base);
        let requests = Arc::new(Mutex::new(Vec::new()));
        let received = Arc::clone(&requests);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let worker = thread::spawn(move || {
            while !stopped.load(Ordering::Relaxed) {
                let mut stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("HTTP accept failed: {error}"),
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut bytes = Vec::new();
                let mut buffer = [0; 1024];
                while !bytes.windows(4).any(|window| window == b"\r\n\r\n") {
                    let count = stream.read(&mut buffer).unwrap();
                    assert_ne!(count, 0);
                    bytes.extend_from_slice(&buffer[..count]);
                }
                let request = String::from_utf8(bytes).unwrap();
                let path = request
                    .lines()
                    .next()
                    .unwrap()
                    .split_whitespace()
                    .nth(1)
                    .unwrap();
                received.lock().unwrap().push(path.to_owned());
                let fallback = Reply::new("Content-Type: text/plain\r\n", "unexpected request");
                let reply = routes.get(path).unwrap_or(&fallback);
                let status = if path == "/allowed/redirect" {
                    "302 Found"
                } else {
                    "200 OK"
                };
                write!(stream, "HTTP/1.1 {status}\r\n{}Cache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", reply.headers, reply.body.len(), reply.body).unwrap();
            }
        });
        Self {
            base,
            requests,
            stop,
            worker: Some(worker),
        }
    }

    fn requests(&self) -> Vec<String> {
        let mut paths = self.requests.lock().unwrap().clone();
        paths.sort();
        paths
    }

    fn load(&self, runtime: &BrowserRuntime, path: &str) -> Page {
        tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(browser::load_page(
                &runtime.request_controller(None),
                self.base.join(path).unwrap().as_str(),
            ))
            .unwrap()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.worker.take().unwrap().join().unwrap();
    }
}

struct Quiet;
impl webapis::ConsoleSink for Quiet {
    fn log(&self, _message: &str) {}
}
impl webapis::AlertSink for Quiet {
    fn alert(&self, _message: &str) {}
}

fn open(runtime: &BrowserRuntime, page: &Page) -> PageSession {
    runtime
        .open_page(
            page,
            Arc::new(Quiet),
            Arc::new(Quiet),
            runtime.request_controller(None),
            runtime.security_context_for_url(&page.url),
        )
        .unwrap()
}

/// Runs `fetch_call` in `session` and returns the message it rejects with.
/// `fetch()` returns a real promise, so its reaction runs as a microtask.
fn rejected(session: &PageSession, fetch_call: &str) -> String {
    session
        .evaluate_script(&format!(
            "var rejection = 'not rejected'; ({fetch_call}).catch(function (e) {{ rejection = e.message; }});"
        ))
        .unwrap();
    session
        .run_until_idle(std::time::Duration::from_secs(5))
        .unwrap();
    let js::Value::String(error) = session.evaluate_script("rejection").unwrap() else {
        panic!("fetch must reject")
    };
    error
}

#[test]
fn default_none_captures_headers_and_blocks_external_and_inline_sources() {
    let server = Server::new(|_| {
        HashMap::from([(
            "/deny",
            Reply::new(
                "Content-Type: text/html\r\nContent-Security-Policy: default-src 'none'\r\n",
                "<link rel='stylesheet' href='/blocked.css'><style>body { color: red }</style><script src='/blocked.js'></script><script>var inlineRan = true;</script><img src='/blocked.png'>",
            ),
        )])
    });
    let runtime = BrowserRuntime::in_memory();
    let page = server.load(&runtime, "deny");
    let policy = page.resources.document_policy.as_ref().unwrap();
    assert_eq!(policy.document_url, server.base.join("deny").unwrap());
    assert_eq!(policy.content_security_policies, ["default-src 'none'"]);
    assert!(page.scripts.iter().all(String::is_empty));
    assert!(page.stylesheets.iter().all(String::is_empty));
    assert!(page.resources.images.is_empty());
    assert!(page.resources.fonts.is_empty());
    let session = open(&runtime, &page);
    assert_eq!(
        session.evaluate_script("typeof inlineRan").unwrap(),
        js::Value::String("undefined".into())
    );
    assert_eq!(server.requests(), ["/deny"]);
}

#[test]
fn script_self_loads_external_code_and_blocks_inline_code() {
    let server = Server::new(|_| {
        HashMap::from([
            (
                "/self",
                Reply::new(
                    "Content-Type: text/html\r\nContent-Security-Policy: script-src 'self'\r\n",
                    "<script src='/allowed.js'></script><script>var inlineRan = true;</script>",
                ),
            ),
            (
                "/allowed.js",
                Reply::new(
                    "Content-Type: text/javascript\r\n",
                    "var externalRan = true;",
                ),
            ),
        ])
    });
    let runtime = BrowserRuntime::in_memory();
    let page = server.load(&runtime, "self");
    let session = open(&runtime, &page);
    assert_eq!(
        session.evaluate_script("externalRan").unwrap(),
        js::Value::Boolean(true)
    );
    assert_eq!(
        session.evaluate_script("typeof inlineRan").unwrap(),
        js::Value::String("undefined".into())
    );
    assert_eq!(server.requests(), ["/allowed.js", "/self"]);
}

#[test]
fn javascript_fetch_inherits_connect_policy_and_rechecks_redirects() {
    let server = Server::new(|base| {
        HashMap::from([
            (
                "/connect-none",
                Reply::new(
                    "Content-Type: text/html\r\nContent-Security-Policy: connect-src 'none'; script-src 'unsafe-inline'\r\n",
                    "<script>fetch('/boot-blocked');</script>",
                ),
            ),
            (
                "/connect-path",
                Reply::new(
                    &format!(
                        "Content-Type: text/html\r\nContent-Security-Policy: connect-src {}\r\n",
                        base.join("allowed/").unwrap()
                    ),
                    "<p>Ready</p>",
                ),
            ),
            (
                "/allowed/redirect",
                Reply::new("Location: /redirect-blocked\r\n", ""),
            ),
        ])
    });
    let runtime = BrowserRuntime::in_memory();
    let page = server.load(&runtime, "connect-none");
    let session = open(&runtime, &page);
    let error = rejected(&session, "fetch('/later-blocked')");
    assert!(error.contains("document security policy"), "{error}");
    assert_eq!(server.requests(), ["/connect-none"]);
    let page = server.load(&runtime, "connect-path");
    let session = open(&runtime, &page);
    let error = rejected(&session, "fetch('/allowed/redirect')");
    assert!(error.contains("document security policy"), "{error}");
    assert_eq!(
        server.requests(),
        ["/allowed/redirect", "/connect-none", "/connect-path"]
    );
}

#[test]
fn nosniff_rejects_script_and_stylesheet_with_incorrect_mime() {
    let server = Server::new(|_| {
        HashMap::from([
            (
                "/mime",
                Reply::new(
                    "Content-Type: text/html\r\n",
                    "<script src='/wrong.js'></script><link rel='stylesheet' href='/wrong.css'>",
                ),
            ),
            (
                "/wrong.js",
                Reply::new(
                    "Content-Type: text/plain\r\nX-Content-Type-Options: nosniff\r\n",
                    "var wrongMimeRan = true;",
                ),
            ),
            (
                "/wrong.css",
                Reply::new(
                    "Content-Type: text/plain\r\nX-Content-Type-Options: nosniff\r\n",
                    "body { color: red }",
                ),
            ),
        ])
    });
    let runtime = BrowserRuntime::in_memory();
    let page = server.load(&runtime, "mime");
    assert!(page.scripts.iter().all(String::is_empty));
    assert!(page.stylesheets.iter().all(String::is_empty));
    let session = open(&runtime, &page);
    assert_eq!(
        session.evaluate_script("typeof wrongMimeRan").unwrap(),
        js::Value::String("undefined".into())
    );
    assert_eq!(server.requests(), ["/mime", "/wrong.css", "/wrong.js"]);
}

#[test]
fn cross_origin_fonts_require_cors_response_authorization() {
    let server = Server::new(|base| {
        let mut cross = base.clone();
        cross.set_host(Some("localhost")).unwrap();
        HashMap::from([
            (
                "/fonts",
                Reply::new(
                    "Content-Type: text/html\r\n",
                    &format!(
                        "<style>@font-face {{ font-family: Good; src: url({}) }} @font-face {{ font-family: Bad; src: url({}) }}</style>",
                        cross.join("good.woff2").unwrap(),
                        cross.join("bad.woff2").unwrap()
                    ),
                ),
            ),
            (
                "/good.woff2",
                Reply::new(
                    "Content-Type: font/woff2\r\nAccess-Control-Allow-Origin: *\r\n",
                    "font bytes",
                ),
            ),
            (
                "/bad.woff2",
                Reply::new("Content-Type: font/woff2\r\n", "font bytes"),
            ),
        ])
    });
    let page = server.load(&BrowserRuntime::in_memory(), "fonts");
    assert_eq!(page.resources.fonts.len(), 1);
    assert_eq!(page.resources.fonts[0].family, "Good");
    assert!(page.resources.fonts[0].url.ends_with("/good.woff2"));
    assert_eq!(server.requests(), ["/bad.woff2", "/fonts", "/good.woff2"]);
}

#[test]
fn external_scripts_need_unsafe_eval_for_string_timers_but_can_schedule_functions() {
    let server = Server::new(|_| {
        HashMap::from([
            (
                "/timers-denied",
                Reply::new(
                    "Content-Type: text/html\r\nContent-Security-Policy: script-src 'self'\r\n",
                    "<script src='/timers.js'></script>",
                ),
            ),
            (
                "/timers-allowed",
                Reply::new(
                    "Content-Type: text/html\r\nContent-Security-Policy: script-src 'self' 'unsafe-eval'\r\n",
                    "<script src='/timers.js'></script>",
                ),
            ),
            (
                "/timers.js",
                Reply::new(
                    "Content-Type: text/javascript\r\n",
                    "var stringRejected = false; var stringRan = false; var functionRan = false; setTimeout(function () { functionRan = true; }, 0); try { setTimeout('stringRan = true;', 0); } catch (error) { stringRejected = true; }",
                ),
            ),
        ])
    });
    let runtime = BrowserRuntime::in_memory();
    for (path, allow_string) in [("timers-denied", false), ("timers-allowed", true)] {
        let page = server.load(&runtime, path);
        let session = open(&runtime, &page);
        assert!(session.initial_script_errors().is_empty());
        assert_eq!(
            session.evaluate_script("stringRejected").unwrap(),
            js::Value::Boolean(!allow_string),
        );
        session.run_timers().unwrap();
        assert_eq!(
            session.evaluate_script("functionRan").unwrap(),
            js::Value::Boolean(true),
        );
        assert_eq!(
            session.evaluate_script("stringRan").unwrap(),
            js::Value::Boolean(allow_string),
        );
    }
    assert_eq!(
        server.requests(),
        [
            "/timers-allowed",
            "/timers-denied",
            "/timers.js",
            "/timers.js"
        ]
    );
}

#[test]
fn default_none_keeps_live_computed_styles_blocked_after_dom_mutations() {
    let server = Server::new(|_| {
        HashMap::from([(
            "/live-style",
            Reply::new(
                "Content-Type: text/html\r\nContent-Security-Policy: default-src 'none'\r\n",
                "<main id='root'><style>#target { color: red; }</style><p id='target' style='color: green'>Text</p></main>",
            ),
        )])
    });
    let runtime = BrowserRuntime::in_memory();
    let page = server.load(&runtime, "live-style");
    let session = open(&runtime, &page);
    // Evaluate through the inspection host to exercise DOM policy after boot.
    // No page source is granted execution merely to inspect its computed style.
    assert_eq!(
        session.evaluate_script(
            "var target = document.getElementById('target'); var before = window.getComputedStyle(target).color; var inserted = document.createElement('style'); inserted.textContent = '#target { color: blue; }'; document.getElementById('root').appendChild(inserted); target.setAttribute('style', 'color: purple'); before !== 'red' && before !== 'green' && window.getComputedStyle(target).color === before"
        ).unwrap(),
        js::Value::Boolean(true),
    );
    assert_eq!(server.requests(), ["/live-style"]);
}

#[test]
fn navigate_to_and_sandbox_gate_location_navigation() {
    let server = Server::new(|_| {
        HashMap::from([
            (
                "/navigation-allowed",
                Reply::new(
                    "Content-Type: text/html\r\nContent-Security-Policy: sandbox allow-scripts allow-top-navigation; navigate-to 'self'; script-src 'unsafe-inline'\r\n",
                    "<script>location.href = '/permitted'</script>",
                ),
            ),
            (
                "/navigation-blocked",
                Reply::new(
                    "Content-Type: text/html\r\nContent-Security-Policy: sandbox allow-scripts; navigate-to 'self'; script-src 'unsafe-inline'\r\n",
                    "<script>location.href = '/blocked'</script>",
                ),
            ),
        ])
    });
    let runtime = BrowserRuntime::in_memory();
    let navigations = Arc::new(Mutex::new(Vec::new()));
    for (path, expected) in [
        ("navigation-allowed", vec!["/permitted"]),
        ("navigation-blocked", Vec::new()),
    ] {
        let page = server.load(&runtime, path);
        navigations.lock().unwrap().clear();
        let observed = Arc::clone(&navigations);
        let _session = runtime
            .open_page_with_navigation(
                &page,
                Arc::new(Quiet),
                Arc::new(Quiet),
                runtime.request_controller(None),
                runtime.security_context_for_url(&page.url),
                Arc::new(move |url, _| observed.lock().unwrap().push(url.path().to_owned())),
            )
            .unwrap();
        assert_eq!(navigations.lock().unwrap().as_slice(), expected);
    }
}

#[test]
fn require_sri_for_blocks_missing_metadata_and_uses_valid_metadata() {
    let server = Server::new(|_| {
        HashMap::from([
            (
                "/sri-missing",
                Reply::new(
                    "Content-Type: text/html\r\nContent-Security-Policy: require-sri-for script style\r\n",
                    "<link rel='stylesheet' href='/missing.css'><script src='/missing.js'></script>",
                ),
            ),
            (
                "/sri-valid",
                Reply::new(
                    "Content-Type: text/html\r\nContent-Security-Policy: require-sri-for script style\r\n",
                    "<link rel='stylesheet' href='/valid.css' integrity='sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU='><script src='/valid.js' integrity='sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU='></script>",
                ),
            ),
            ("/valid.css", Reply::new("Content-Type: text/css\r\n", "")),
            (
                "/valid.js",
                Reply::new("Content-Type: text/javascript\r\n", ""),
            ),
        ])
    });
    let runtime = BrowserRuntime::in_memory();
    let missing = server.load(&runtime, "sri-missing");
    assert!(missing.stylesheets.is_empty());
    assert_eq!(missing.scripts, [""]);
    let valid = server.load(&runtime, "sri-valid");
    assert_eq!(valid.stylesheets, [""]);
    assert_eq!(valid.scripts, [""]);
    assert_eq!(
        server.requests(),
        ["/sri-missing", "/sri-valid", "/valid.css", "/valid.js"]
    );
}
