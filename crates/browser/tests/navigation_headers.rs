//! The request headers a real browser navigation sends, captured by a local
//! server, and document decoding by the response's declared charset.
//!
//! Sites choose between modern and legacy markup from these headers (Google
//! serves its "basic HTML" page to a bare `byui-browser/0.1` User-Agent), so
//! the browser must present Chrome-equivalent navigation headers.

use browser::BrowserRuntime;
use std::{
    io::{Read, Write},
    net::TcpListener,
    thread,
    time::{Duration, Instant},
};

/// Serves `responses` in order, one per connection, and returns the raw
/// request heads it received.
fn server(responses: Vec<Vec<u8>>) -> (String, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let handle = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut requests = Vec::new();
        for response in responses {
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
            let mut request = Vec::new();
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            requests.push(String::from_utf8(request).unwrap().to_ascii_lowercase());
            stream.write_all(&response).unwrap();
        }
        requests
    });
    (base, handle)
}

fn response(content_type: &str, body: &[u8]) -> Vec<u8> {
    let mut response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    response.extend_from_slice(body);
    response
}

fn header<'a>(request: &'a str, name: &str) -> Option<&'a str> {
    request.lines().find_map(|line| {
        line.strip_prefix(name)
            .and_then(|rest| rest.strip_prefix(": "))
            .map(str::trim)
    })
}

#[test]
fn typed_navigation_sends_chrome_equivalent_headers_and_decodes_windows_1252() {
    // "café" in windows-1252, declared as ISO-8859-1 like Google's basic page.
    let (base, server) = server(vec![
        response(
            "text/html; charset=ISO-8859-1",
            b"<link rel=stylesheet href=/s.css><p>caf\xe9</p>",
        ),
        response("text/css", b"p{}"),
    ]);
    let runtime = BrowserRuntime::in_memory();
    let controller = runtime.request_controller(None);
    let page = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(browser::load_page(&controller, &base))
        .unwrap();
    let requests = server.join().unwrap();
    assert_eq!(
        page.html,
        "<link rel=stylesheet href=/s.css><p>caf\u{e9}</p>"
    );

    let navigation = &requests[0];
    let user_agent = common::USER_AGENT.to_ascii_lowercase();
    assert_eq!(header(navigation, "user-agent"), Some(user_agent.as_str()));
    assert!(user_agent.contains("chrome/142.0.0.0"));
    assert!(
        header(navigation, "accept")
            .is_some_and(|accept| accept.starts_with("text/html,application/xhtml+xml,"))
    );
    let language = common::locale::user_accept_language().to_ascii_lowercase();
    assert_eq!(
        header(navigation, "accept-language"),
        Some(language.as_str())
    );
    let encodings = header(navigation, "accept-encoding").unwrap();
    for encoding in ["gzip", "deflate", "br", "zstd"] {
        assert!(encodings.contains(encoding), "missing {encoding}");
    }
    let brands = common::user_agent::SEC_CH_UA.to_ascii_lowercase();
    assert_eq!(header(navigation, "sec-ch-ua"), Some(brands.as_str()));
    assert_eq!(header(navigation, "sec-ch-ua-mobile"), Some("?0"));
    assert!(header(navigation, "sec-ch-ua-platform").is_some());
    assert_eq!(header(navigation, "upgrade-insecure-requests"), Some("1"));
    assert_eq!(header(navigation, "sec-fetch-site"), Some("none"));
    assert_eq!(header(navigation, "sec-fetch-mode"), Some("navigate"));
    assert_eq!(header(navigation, "sec-fetch-dest"), Some("document"));
    assert_eq!(header(navigation, "sec-fetch-user"), Some("?1"));

    let stylesheet = &requests[1];
    assert_eq!(header(stylesheet, "user-agent"), Some(user_agent.as_str()));
    assert_eq!(header(stylesheet, "accept"), Some("text/css,*/*;q=0.1"));
    assert_eq!(header(stylesheet, "sec-fetch-dest"), Some("style"));
    assert_eq!(header(stylesheet, "sec-fetch-site"), Some("same-origin"));
    assert_eq!(header(stylesheet, "upgrade-insecure-requests"), None);
    assert_eq!(header(stylesheet, "sec-fetch-user"), None);
}

#[test]
fn meta_charset_decodes_a_document_without_a_transport_charset() {
    let (base, server) = server(vec![response(
        "text/html",
        b"<meta charset=windows-1252><p>na\xefve</p>",
    )]);
    let runtime = BrowserRuntime::in_memory();
    let page = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(browser::load_page(&runtime.request_controller(None), &base))
        .unwrap();
    server.join().unwrap();
    assert!(page.html.ends_with("<p>na\u{ef}ve</p>"));
}
