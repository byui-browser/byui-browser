//! HTTP regressions for headless session cookies and navigation context.

use browser::BrowserRuntime;
use mcp::{BrowserBackend, HeadlessBrowser, HeadlessOptions};
use net::Url;
use security::{Origin, permissions::PermissionKind};
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

struct ObservedRequest {
    path: String,
    cookie: String,
}

/// Serves a bounded number of requests and records the actual Cookie headers.
fn serve(request_count: usize) -> (Url, mpsc::Receiver<ObservedRequest>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let target = base.join("after-startup").unwrap();
    let link_target = base.join("after-link").unwrap();
    let (sender, receiver) = mpsc::channel();
    let worker = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(30);
        for _ in 0..request_count {
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "HTTP fixture timed out");
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("accept failed: {error}"),
                }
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
            let cookie = request
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("cookie").then(|| value.trim())
                })
                .unwrap_or("");
            sender
                .send(ObservedRequest {
                    path: path.into(),
                    cookie: cookie.into(),
                })
                .unwrap();
            let headers = match path {
                "/document-set" => "Set-Cookie: document=one; HttpOnly; Path=/\r\n",
                "/script-set" => "Set-Cookie: script=two; HttpOnly; Path=/\r\n",
                "/seed" => {
                    "Set-Cookie: strict=one; SameSite=Strict; Path=/\r\nSet-Cookie: lax=two; SameSite=Lax; Path=/\r\n"
                }
                _ => "",
            };
            let body = match path {
                "/startup" => format!("<script>location.href = '{target}';</script>"),
                "/source" => format!("<a id='target' href='{link_target}'>Follow</a>"),
                _ => "<p>Loaded</p>".to_owned(),
            };
            write!(stream, "HTTP/1.1 200 OK\r\n{headers}Content-Type: text/html\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    (base, receiver, worker)
}

fn grant(runtime: &BrowserRuntime, url: &Url) {
    runtime.grant_permission(
        Origin::new(url.scheme(), url.host_str().unwrap(), url.port()),
        PermissionKind::Cookies,
    );
}

fn observed(receiver: &mpsc::Receiver<ObservedRequest>, path: &str, cookie: &str) {
    let request = receiver.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(request.path, path);
    assert_eq!(request.cookie, cookie, "Cookie header for {path}");
}

#[test]
fn navigation_and_script_fetches_share_cookies_across_page_sessions() {
    let (base, requests, server) = serve(7);
    let runtime = BrowserRuntime::in_memory();
    grant(&runtime, &base);
    let mut browser =
        HeadlessBrowser::with_runtime(runtime.clone(), HeadlessOptions::default()).unwrap();
    browser
        .navigate(base.join("document-set").unwrap().as_str())
        .unwrap();
    observed(&requests, "/document-set", "");
    browser.evaluate("fetch('/script-set')").unwrap();
    observed(&requests, "/script-set", "document=one");
    browser
        .navigate(base.join("next").unwrap().as_str())
        .unwrap();
    observed(&requests, "/next", "document=one; script=two");
    browser.evaluate("fetch('/echo')").unwrap();
    observed(&requests, "/echo", "document=one; script=two");
    browser.reload().unwrap();
    observed(&requests, "/next", "document=one; script=two");
    let mut shared = HeadlessBrowser::with_runtime(runtime, HeadlessOptions::default()).unwrap();
    shared
        .navigate(base.join("echo").unwrap().as_str())
        .unwrap();
    observed(&requests, "/echo", "document=one; script=two");
    let isolated_runtime = BrowserRuntime::in_memory();
    grant(&isolated_runtime, &base);
    let mut isolated =
        HeadlessBrowser::with_runtime(isolated_runtime, HeadlessOptions::default()).unwrap();
    isolated
        .navigate(base.join("echo").unwrap().as_str())
        .unwrap();
    observed(&requests, "/echo", "");
    server.join().unwrap();
}

#[test]
fn page_driven_cross_site_navigations_withhold_strict_cookies() {
    let (base, requests, server) = serve(11);
    let mut source = base.clone();
    source.set_host(Some("localhost")).unwrap();
    let runtime = BrowserRuntime::in_memory();
    grant(&runtime, &base);
    grant(&runtime, &source);
    let mut browser = HeadlessBrowser::with_runtime(runtime, HeadlessOptions::default()).unwrap();
    browser
        .navigate(base.join("seed").unwrap().as_str())
        .unwrap();
    observed(&requests, "/seed", "");
    browser
        .navigate(source.join("source").unwrap().as_str())
        .unwrap();
    observed(&requests, "/source", "");
    browser
        .evaluate(&format!(
            "location.href = '{}';",
            base.join("after-evaluate").unwrap()
        ))
        .unwrap();
    observed(&requests, "/after-evaluate", "lax=two");
    browser.reload().unwrap();
    observed(&requests, "/after-evaluate", "strict=one; lax=two");
    browser
        .navigate(source.join("startup").unwrap().as_str())
        .unwrap();
    observed(&requests, "/startup", "");
    observed(&requests, "/after-startup", "lax=two");
    browser
        .navigate(source.join("source").unwrap().as_str())
        .unwrap();
    observed(&requests, "/source", "");
    let target = browser
        .document()
        .unwrap()
        .get_element_by_id("target")
        .unwrap();
    browser.click(target).unwrap();
    observed(&requests, "/after-link", "lax=two");
    browser.go_back().unwrap();
    observed(&requests, "/source", "");
    browser.go_forward().unwrap();
    observed(&requests, "/after-link", "lax=two");
    // Direct tool navigation retains the address-bar semantics that allow Strict.
    browser
        .navigate(base.join("direct").unwrap().as_str())
        .unwrap();
    observed(&requests, "/direct", "strict=one; lax=two");
    server.join().unwrap();
}
