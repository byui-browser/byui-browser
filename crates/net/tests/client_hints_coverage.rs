//! End-to-end coverage for client hints and the default `User-Agent`: a
//! document response's `Accept-CH` makes later requests to the same origin
//! carry `Sec-CH-Prefers-Color-Scheme`.

mod common;

use std::sync::{Arc, Mutex};

use common::{TestServer, runtime};
use net::{
    CachePartitionService, ClientHints, Config, CookieService, Request, RequestController,
    RequestDestination, RequestError, RequestPolicyService, ResponseInfo, ResponsePolicyService,
    ServiceWorkerDecision, ServiceWorkerService,
};

struct TestServices;

impl RequestPolicyService for TestServices {
    fn check_request(&self, _request: &Request) -> Result<(), RequestError> {
        Ok(())
    }
}

impl ResponsePolicyService for TestServices {
    fn check_response(&self, _request: &Request, _info: &ResponseInfo) -> Result<(), RequestError> {
        Ok(())
    }
}

impl CookieService for TestServices {
    fn cookie_header(&self, _request: &Request) -> Result<Option<String>, RequestError> {
        Ok(None)
    }

    fn store_set_cookie(
        &self,
        _request: &Request,
        _values: &[net::HeaderValue],
    ) -> Result<(), RequestError> {
        Ok(())
    }
}

impl ServiceWorkerService for TestServices {
    fn service_worker(&self, _request: &Request) -> Result<ServiceWorkerDecision, RequestError> {
        Ok(ServiceWorkerDecision::Network)
    }
}

impl CachePartitionService for TestServices {
    fn cache_partition(&self, _request: &Request) -> Result<String, RequestError> {
        Ok("test-partition".into())
    }
}

/// Starts a server that records every request head and answers with
/// `extra_headers` added to a small `200` response.
fn recording_server(extra_headers: &'static str) -> (TestServer, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorder = Arc::clone(&seen);
    let server = TestServer::start(4, move |request| {
        recorder.lock().unwrap().push(request.to_ascii_lowercase());
        format!(
            "HTTP/1.1 200 OK\r\n{extra_headers}Content-Length: 2\r\nConnection: close\r\n\r\nok"
        )
        .into_bytes()
    });
    (server, seen)
}

fn fetch(controller: &RequestController, url: &str, destination: RequestDestination) {
    let mut request = Request::get(url);
    request.set_destination(destination);
    let response = runtime().block_on(controller.fetch(request)).unwrap();
    assert_eq!(runtime().block_on(response.body.bytes()).unwrap(), b"ok");
}

fn controller(hints: Option<Arc<ClientHints>>) -> RequestController {
    let mut builder = RequestController::builder(Config::default())
        .with_browser_capabilities(Arc::new(TestServices));
    if let Some(hints) = hints {
        builder = builder.with_client_hints(hints);
    }
    builder.build().unwrap()
}

const HINT_LINE: &str = "sec-ch-prefers-color-scheme:";

#[test]
fn document_response_accept_ch_adds_the_hint_to_later_requests() {
    let (server, seen) = recording_server("Accept-CH: Sec-CH-Prefers-Color-Scheme\r\n");
    let hints = Arc::new(ClientHints::new());
    let controller = controller(Some(Arc::clone(&hints)));
    let page = format!("{}/page", server.url());
    let script = format!("{}/app.js", server.url());

    fetch(&controller, &page, RequestDestination::Document);
    fetch(&controller, &script, RequestDestination::Empty);
    hints.set_prefers_dark(true);
    fetch(
        &controller,
        &format!("{}/other.js", server.url()),
        RequestDestination::Empty,
    );
    server.join();

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 3);
    // The first load of the origin goes out without hints.
    assert!(!seen[0].contains(HINT_LINE), "{}", seen[0]);
    assert!(
        seen[1].contains("sec-ch-prefers-color-scheme: light"),
        "{}",
        seen[1]
    );
    assert!(
        seen[2].contains("sec-ch-prefers-color-scheme: dark"),
        "{}",
        seen[2]
    );
}

#[test]
fn accept_ch_on_a_subresource_response_is_ignored() {
    let (server, seen) = recording_server("Accept-CH: Sec-CH-Prefers-Color-Scheme\r\n");
    let controller = controller(Some(Arc::new(ClientHints::new())));
    fetch(
        &controller,
        &format!("{}/a.js", server.url()),
        RequestDestination::Empty,
    );
    fetch(
        &controller,
        &format!("{}/b.js", server.url()),
        RequestDestination::Script,
    );
    server.join();
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .all(|head| !head.contains(HINT_LINE))
    );
}

#[test]
fn without_client_hints_nothing_is_sent_even_after_accept_ch() {
    let (server, seen) = recording_server("Accept-CH: Sec-CH-Prefers-Color-Scheme\r\n");
    let controller = controller(None);
    fetch(
        &controller,
        &format!("{}/page", server.url()),
        RequestDestination::Document,
    );
    fetch(
        &controller,
        &format!("{}/app.js", server.url()),
        RequestDestination::Empty,
    );
    server.join();
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .all(|head| !head.contains(HINT_LINE))
    );
}

#[test]
fn a_document_response_without_accept_ch_opts_in_nothing() {
    let (server, seen) = recording_server("");
    let controller = controller(Some(Arc::new(ClientHints::new())));
    fetch(
        &controller,
        &format!("{}/page", server.url()),
        RequestDestination::Document,
    );
    fetch(
        &controller,
        &format!("{}/app.js", server.url()),
        RequestDestination::Empty,
    );
    server.join();
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .all(|head| !head.contains(HINT_LINE))
    );
}

#[test]
fn unsupported_hints_in_accept_ch_send_nothing() {
    let (server, seen) = recording_server("Accept-CH: Sec-CH-UA, DPR, Viewport-Width\r\n");
    let controller = controller(Some(Arc::new(ClientHints::new())));
    fetch(
        &controller,
        &format!("{}/page", server.url()),
        RequestDestination::Document,
    );
    fetch(
        &controller,
        &format!("{}/app.js", server.url()),
        RequestDestination::Empty,
    );
    server.join();
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .all(|head| !head.contains(HINT_LINE))
    );
}

#[test]
fn opt_ins_from_a_store_apply_to_the_first_request() {
    let dir = std::env::temp_dir().join(format!("byui-client-hints-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (server, seen) = recording_server("");
    let origin = server.url();
    let store = dir.join("hints");
    std::fs::write(&store, format!("{origin}\tsec-ch-prefers-color-scheme\n")).unwrap();
    let hints = Arc::new(ClientHints::with_store(&store));
    hints.set_prefers_dark(true);
    let controller = controller(Some(hints));
    fetch(
        &controller,
        &format!("{origin}/page"),
        RequestDestination::Document,
    );
    server.join();
    assert!(
        seen.lock().unwrap()[0].contains("sec-ch-prefers-color-scheme: dark"),
        "{}",
        seen.lock().unwrap()[0]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn default_user_agent_is_the_chrome_compatible_identity() {
    let (server, seen) = recording_server("");
    let controller = RequestController::builder(Config::default())
        .with_browser_capabilities(Arc::new(TestServices))
        .build()
        .unwrap();
    fetch(
        &controller,
        &format!("{}/page", server.url()),
        RequestDestination::Document,
    );
    server.join();
    let head = seen.lock().unwrap()[0].clone();
    let line = head
        .lines()
        .find(|line| line.starts_with("user-agent:"))
        .unwrap_or_else(|| panic!("no user-agent in {head}"));
    assert_eq!(
        line,
        format!("user-agent: {}", ::common::USER_AGENT.to_ascii_lowercase())
    );
}

#[test]
fn default_config_uses_the_shared_user_agent_constant() {
    let config = Config::default();
    assert_eq!(
        config
            .user_agent
            .as_ref()
            .and_then(|value| value.to_str().ok()),
        Some(::common::USER_AGENT)
    );
}
