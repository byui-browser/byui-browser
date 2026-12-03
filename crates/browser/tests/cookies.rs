//! End-to-end cookie ownership and network enforcement across controllers.
use browser::{BrowserRuntime, PageLoader};
use net::{CredentialsMode, FetchEnvironment, Request, RequestDestination, Url};
use security::{Origin, permissions::PermissionKind};
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

fn fixture(requests: usize) -> (Url, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let redirect_target = base.join("page").unwrap();
    listener.set_nonblocking(true).unwrap();
    let server = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(15);
        for _ in 0..requests {
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            Instant::now() < deadline,
                            "fixture timed out awaiting request"
                        );
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("accept failed: {error}"),
                }
            };
            // On Windows, accepted sockets inherit the listener's nonblocking
            // mode. The listener polls for connections, but request reads must
            // block until the complete HTTP header arrives.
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
                    let (key, value) = line.split_once(':')?;
                    key.eq_ignore_ascii_case("cookie").then(|| value.trim())
                })
                .unwrap_or("none");
            let response = if path == "/set" {
                "HTTP/1.1 302 Found\r\nLocation: /page\r\nSet-Cookie: sid=one; HttpOnly; Path=/\r\nSet-Cookie: rejected=bad; Secure\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()
            } else if path == "/cross" {
                format!(
                    "HTTP/1.1 302 Found\r\nLocation: {redirect_target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
            } else {
                let body = match path {
                    "/resources" => "<script src='/same.js'></script>".to_owned(),
                    "/same.js" => format!("// {cookie}"),
                    _ => format!("<p>{cookie}</p>"),
                };
                let extra = if path == "/strict" {
                    "Set-Cookie: strict=two; SameSite=Strict; Path=/\r\n"
                } else {
                    ""
                };
                format!(
                    "HTTP/1.1 200 OK\r\n{extra}Content-Type: text/html\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
            };
            stream.write_all(response.as_bytes()).unwrap();
        }
    });
    (base, server)
}
fn grant(runtime: &BrowserRuntime, url: &Url) {
    runtime.grant_permission(
        Origin::new(url.scheme(), url.host_str().unwrap(), url.port()),
        PermissionKind::Cookies,
    );
}
fn request(url: &Url) -> Request {
    let mut request = Request::get(url.as_str());
    request.set_environment(FetchEnvironment::from_url(url.clone()).unwrap());
    request
}

#[test]
fn loader_redirect_cookies_survive_navigation_and_controller_recreation_but_not_new_sessions() {
    let (base, server) = fixture(5);
    let runtime = BrowserRuntime::in_memory();
    grant(&runtime, &base);
    let loader = PageLoader::with_runtime(&runtime).unwrap();
    let (send, receive) = mpsc::channel();
    loader.load(base.join("set").unwrap().as_str(), move |navigation| {
        send.send(navigation).unwrap()
    });
    let navigation = receive.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(navigation.result.unwrap().html, "<p>sid=one</p>");
    drop(loader);

    let executor = tokio::runtime::Runtime::new().unwrap();
    for owner in [&runtime, &runtime.clone()] {
        let controller = owner.request_controller(None);
        let page = executor
            .block_on(browser::load_page(
                &controller,
                base.join("page").unwrap().as_str(),
            ))
            .unwrap();
        assert_eq!(page.html, "<p>sid=one</p>");
    }
    let isolated = BrowserRuntime::in_memory();
    grant(&isolated, &base);
    let page = executor
        .block_on(browser::load_page(
            &isolated.request_controller(None),
            base.join("page").unwrap().as_str(),
        ))
        .unwrap();
    assert_eq!(page.html, "<p>none</p>");
    server.join().unwrap();
}

#[test]
fn credentials_omit_and_current_permission_denial_block_existing_session_cookies() {
    let (base, server) = fixture(5);
    let runtime = BrowserRuntime::in_memory();
    grant(&runtime, &base);
    let controller = runtime.request_controller(None);
    let executor = tokio::runtime::Runtime::new().unwrap();
    executor
        .block_on(browser::load_page(
            &controller,
            base.join("set").unwrap().as_str(),
        ))
        .unwrap();
    let mut omitted = request(&base.join("page").unwrap());
    omitted.set_credentials_mode(CredentialsMode::Omit);
    let response = executor.block_on(controller.fetch(omitted)).unwrap();
    assert!(!response.headers.has("set-cookie"));
    assert_eq!(
        executor.block_on(response.body.text()).unwrap(),
        "<p>none</p>"
    );
    runtime.deny_permission(
        Origin::new(base.scheme(), base.host_str().unwrap(), base.port()),
        PermissionKind::Cookies,
    );
    let response = executor
        .block_on(controller.fetch(request(&base.join("page").unwrap())))
        .unwrap();
    assert_eq!(
        executor.block_on(response.body.text()).unwrap(),
        "<p>none</p>"
    );
    grant(&runtime, &base);
    let response = executor
        .block_on(controller.fetch(request(&base.join("page").unwrap())))
        .unwrap();
    assert_eq!(
        executor.block_on(response.body.text()).unwrap(),
        "<p>sid=one</p>"
    );
    server.join().unwrap();
}

struct Quiet;
impl webapis::ConsoleSink for Quiet {
    fn log(&self, _message: &str) {}
}
impl webapis::AlertSink for Quiet {
    fn alert(&self, _message: &str) {}
}

#[test]
fn page_script_fetch_uses_the_session_jar_without_exposing_set_cookie_headers() {
    let (base, server) = fixture(3);
    let runtime = BrowserRuntime::in_memory();
    grant(&runtime, &base);
    let page = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(browser::load_page(
            &runtime.request_controller(None),
            base.join("set").unwrap().as_str(),
        ))
        .unwrap();
    let session = runtime
        .open_page(
            &page,
            Arc::new(Quiet),
            Arc::new(Quiet),
            runtime.request_controller(None),
            runtime.security_context_for_url(&page.url),
        )
        .unwrap();
    // The Fetch binding's thenable can invoke host callbacks; bytecode callback
    // re-entry belongs to the JS engine and is outside this cookie regression.
    let response = settle(session.evaluate_script("fetch('/page')").unwrap(), "then");
    let js::Value::Object(response) = response else {
        panic!("response object")
    };
    let Some(js::Value::Object(headers)) = response.get("headers") else {
        panic!("headers object")
    };
    assert!(headers.get("set-cookie").is_none());
    let Some(js::Value::Function(text)) = response.get("text") else {
        panic!("text method")
    };
    assert_eq!(
        settle(text.call(&[]).unwrap(), "then"),
        js::Value::String("<p>sid=one</p>".into())
    );
    let rejected = session
        .evaluate_script(
            "fetch('/page', {mode: 'navigate', destination: 'document', initiator: 'document'})",
        )
        .unwrap();
    let js::Value::String(error) = settle(rejected, "catch") else {
        panic!("rejected navigation")
    };
    assert!(error.contains("navigation fetch"));
    server.join().unwrap();
}

fn settle(value: js::Value, method: &str) -> js::Value {
    let js::Value::Object(promise) = value else {
        panic!("thenable")
    };
    let Some(js::Value::Function(callback)) = promise.get(method) else {
        panic!("thenable method")
    };
    callback
        .call(&[js::Value::Function(js::Function::from_host(
            "identity",
            Arc::new(|arguments| Ok(arguments[0].clone())),
        ))])
        .unwrap()
}

#[test]
fn same_origin_subresources_use_the_document_cookie_context() {
    let (base, server) = fixture(4);
    let runtime = BrowserRuntime::in_memory();
    grant(&runtime, &base);
    let controller = runtime.request_controller(None);
    let executor = tokio::runtime::Runtime::new().unwrap();
    executor
        .block_on(browser::load_page(
            &controller,
            base.join("set").unwrap().as_str(),
        ))
        .unwrap();
    let page = executor
        .block_on(browser::load_page(
            &controller,
            base.join("resources").unwrap().as_str(),
        ))
        .unwrap();
    assert_eq!(page.scripts, ["// sid=one"]);
    server.join().unwrap();
}

/// Verifies that a real page load composes the browser-owned cookie and
/// partition capabilities for every same-origin resource class.
#[test]
fn page_load_shares_browser_state_with_scripts_styles_images_and_api_requests() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    listener.set_nonblocking(true).unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let observed_requests = Arc::clone(&requests);
    let server = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(15);
        for _ in 0..5 {
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            Instant::now() < deadline,
                            "fixture timed out awaiting request"
                        );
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
                .unwrap()
                .to_owned();
            let cookie = request
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("cookie")
                        .then(|| value.trim().to_owned())
                })
                .unwrap_or_default();
            observed_requests
                .lock()
                .unwrap()
                .push((path.clone(), cookie));
            let (content_type, body, extra_headers) = match path.as_str() {
                "/page" => (
                    "text/html",
                    "<link rel=stylesheet href=/style.css><script src=/app.js></script><img src=/image.png>",
                    "Set-Cookie: sid=shared; Path=/\r\n",
                ),
                "/style.css" => ("text/css", "body { color: green; }", ""),
                "/app.js" => ("application/javascript", "window.loaded = true;", ""),
                "/image.png" => ("image/png", "png", ""),
                "/api" => ("application/json", "{\"session\":\"shared\"}", ""),
                unexpected => panic!("unexpected request path {unexpected}"),
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\n{extra_headers}Content-Type: {content_type}\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
        }
    });

    let runtime = BrowserRuntime::in_memory();
    grant(&runtime, &base);
    let controller = runtime.request_controller(None);
    let executor = tokio::runtime::Runtime::new().unwrap();
    let page = executor
        .block_on(browser::load_page(
            &controller,
            base.join("page").unwrap().as_str(),
        ))
        .unwrap();
    assert_eq!(page.stylesheets, ["body { color: green; }"]);
    assert_eq!(page.scripts, ["window.loaded = true;"]);
    assert_eq!(page.resources.images.len(), 1);

    let mut api = Request::get(base.join("api").unwrap().as_str());
    api.set_destination(RequestDestination::Empty);
    api.set_environment(FetchEnvironment::from_url(base.clone()).unwrap());
    let api_response = executor.block_on(controller.fetch(api)).unwrap();
    assert_eq!(
        executor.block_on(api_response.body.text()).unwrap(),
        "{\"session\":\"shared\"}"
    );

    server.join().unwrap();
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 5);
    for path in ["/style.css", "/app.js", "/image.png", "/api"] {
        assert!(
            requests
                .iter()
                .any(|(observed_path, cookie)| observed_path == path && cookie == "sid=shared"),
            "{path} did not share the document browser state: {requests:?}"
        );
    }
}

#[test]
fn cross_site_navigation_redirect_withholds_strict_but_allows_lax_cookies() {
    let (base, server) = fixture(6);
    let runtime = BrowserRuntime::in_memory();
    let mut other_site = base.clone();
    other_site.set_host(Some("localhost")).unwrap();
    grant(&runtime, &base);
    grant(&runtime, &other_site);
    let controller = runtime.request_controller(None);
    let executor = tokio::runtime::Runtime::new().unwrap();
    executor
        .block_on(browser::load_page(
            &controller,
            base.join("set").unwrap().as_str(),
        ))
        .unwrap();
    executor
        .block_on(browser::load_page(
            &controller,
            base.join("strict").unwrap().as_str(),
        ))
        .unwrap();
    let cross = executor
        .block_on(browser::load_page(
            &controller,
            other_site.join("cross").unwrap().as_str(),
        ))
        .unwrap();
    assert_eq!(cross.url, base.join("page").unwrap().as_str());
    assert_eq!(cross.html, "<p>sid=one</p>");
    let direct = executor
        .block_on(browser::load_page(
            &controller,
            base.join("page").unwrap().as_str(),
        ))
        .unwrap();
    assert_eq!(direct.html, "<p>sid=one; strict=two</p>");
    server.join().unwrap();
}

#[test]
fn page_initiated_cross_site_navigation_withholds_strict_cookies_without_a_redirect() {
    let (base, server) = fixture(4);
    let runtime = BrowserRuntime::in_memory();
    grant(&runtime, &base);
    let executor = tokio::runtime::Runtime::new().unwrap();
    let controller = runtime.request_controller(None);
    executor
        .block_on(browser::load_page(
            &controller,
            base.join("set").unwrap().as_str(),
        ))
        .unwrap();
    executor
        .block_on(browser::load_page(
            &controller,
            base.join("strict").unwrap().as_str(),
        ))
        .unwrap();
    let loader = PageLoader::with_runtime(&runtime).unwrap();
    let mut source = base.clone();
    source.set_host(Some("localhost")).unwrap();
    let (send, receive) = mpsc::channel();
    loader.load_with_redirects_from(
        base.join("page").unwrap().as_str(),
        Some(source),
        |_| {},
        move |navigation| send.send(navigation).unwrap(),
    );
    assert_eq!(
        receive
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .result
            .unwrap()
            .html,
        "<p>sid=one</p>"
    );
    server.join().unwrap();
}
