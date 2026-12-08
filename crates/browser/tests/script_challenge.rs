//! A search-style flow in which the first response is a JavaScript challenge
//! page: under a nonce-based CSP, its nonced script stores a token with
//! `document.cookie` and reloads, and the server then answers with results
//! because the token cookie arrives with the next request. Also covers error
//! status pages, which are shown rather than replaced with an error page.

use browser::{BrowserRuntime, PageLoader};
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use webapis::{AlertSink, ConsoleSink, NavigationBehavior};

struct Quiet;
impl ConsoleSink for Quiet {
    fn log(&self, _message: &str) {}
}
impl AlertSink for Quiet {
    fn alert(&self, _message: &str) {}
}

const CSP: &str = "object-src 'none';base-uri 'self';script-src 'nonce-n0nce' \
                   'strict-dynamic' 'unsafe-eval' 'unsafe-inline' https: http:";

const CHALLENGE: &str = "<!doctype html><html><head><title>Challenge</title>\
    <script>document.title = 'unnonced ran';</script>\
    <script nonce=\"n0nce\">\
      var plain = document.createElement('script');\
      plain.text = 'window.ranPlain = 1';\
      document.head.appendChild(plain);\
      var nonced = document.createElement('script');\
      nonced.setAttribute('nonce', 'n0nce');\
      nonced.text = 'window.ranNonced = 1';\
      document.head.appendChild(nonced);\
      document.cookie = 'tok=solved; path=/';\
      location.replace('/search?q=rust&solved=1');\
    </script></head><body></body></html>";

/// Serves `requests` requests: `/search` answers with the challenge page
/// unless the `tok` cookie is present, and `/limited` with a 429 page.
fn fixture(requests: usize) -> (net::Url, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = net::Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    listener.set_nonblocking(true).unwrap();
    let server = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(20);
        for _ in 0..requests {
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "fixture timed out");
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
                    let (key, value) = line.split_once(':')?;
                    key.eq_ignore_ascii_case("cookie")
                        .then(|| value.trim().to_owned())
                })
                .unwrap_or_default();
            let (status, extra, body) = if path.starts_with("/limited") {
                (
                    "429 Too Many Requests",
                    "",
                    "<p>unusual traffic</p>".to_owned(),
                )
            } else if cookie.contains("tok=solved") {
                ("200 OK", "", format!("<h3>results for {path}</h3>"))
            } else {
                (
                    "200 OK",
                    "Set-Cookie: sid=first; HttpOnly; Path=/\r\n",
                    CHALLENGE.to_owned(),
                )
            };
            let response = format!(
                "HTTP/1.1 {status}\r\n{extra}Content-Security-Policy: {CSP}\r\nContent-Type: text/html\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
        }
    });
    (base, server)
}

fn load(loader: &PageLoader, url: &str) -> browser::Navigation {
    let (send, receive) = mpsc::channel();
    loader.load(url, move |navigation| send.send(navigation).unwrap());
    receive.recv_timeout(Duration::from_secs(10)).unwrap()
}

#[test]
fn nonced_challenge_script_sets_a_cookie_that_the_next_request_sends() {
    let (base, server) = fixture(3);
    let runtime = BrowserRuntime::in_memory();
    let loader = PageLoader::with_runtime(&runtime).unwrap();
    let challenge = load(&loader, base.join("search?q=rust").unwrap().as_str())
        .result
        .unwrap();
    assert_eq!(challenge.scripts.len(), 2);
    assert!(
        challenge.scripts[0].is_empty(),
        "unnonced script must not run"
    );

    let navigations: Arc<Mutex<Vec<(net::Url, NavigationBehavior)>>> = Arc::default();
    let recorded = Arc::clone(&navigations);
    let session = runtime
        .open_page_with_navigation(
            &challenge,
            Arc::new(Quiet),
            Arc::new(Quiet),
            runtime.request_controller(None),
            runtime.security_context_for_url(&challenge.url),
            Arc::new(move |url, behavior| recorded.lock().unwrap().push((url, behavior))),
        )
        .unwrap();
    assert!(
        session.initial_script_errors().is_empty(),
        "{:?}",
        session.initial_script_errors()
    );
    session.run_until_idle(Duration::from_secs(2)).unwrap();
    assert_eq!(
        session.evaluate_script("document.title").unwrap(),
        js::Value::String("Challenge".into())
    );
    // Under 'strict-dynamic', inserted inline scripts need the nonce too.
    assert_eq!(
        session
            .evaluate_script("typeof window.ranPlain + ' ' + window.ranNonced")
            .unwrap(),
        js::Value::String("undefined 1".into())
    );
    // The HttpOnly cookie from the response stays hidden from script.
    assert_eq!(
        session.evaluate_script("document.cookie").unwrap(),
        js::Value::String("tok=solved".into())
    );
    let (target, behavior) = navigations.lock().unwrap().last().cloned().unwrap();
    assert_eq!(behavior, NavigationBehavior::Replace);
    assert_eq!(target.path(), "/search");

    let results = load(&loader, target.as_str()).result.unwrap();
    assert!(results.html.contains("results for /search?q=rust"));

    let limited = load(&loader, base.join("limited").unwrap().as_str())
        .result
        .unwrap();
    assert!(limited.html.contains("<p>unusual traffic</p>"));
    server.join().unwrap();
}
