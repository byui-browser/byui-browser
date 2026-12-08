//! Integration tests for the public networking client API.

use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

use crate::{
    AbortController, Body, CacheMode, CachePartitionService, Config, NetworkEvent, NetworkObserver,
    NetworkPhase, Request, RequestController, RequestError, ResponseType,
};
use futures_util::StreamExt;
use reqwest::{
    Method, StatusCode,
    header::{HeaderName, HeaderValue},
};

#[derive(Default)]
struct EventLog(Mutex<Vec<NetworkEvent>>);

struct TestCachePartition;

#[derive(Default)]
struct UpgradeTrace(Mutex<Vec<String>>);

impl crate::RequestPolicyService for UpgradeTrace {
    fn check_request(&self, request: &Request) -> Result<(), RequestError> {
        assert_eq!(
            request
                .environment()
                .document_policy
                .as_ref()
                .unwrap()
                .content_security_policies,
            ["upgrade-insecure-requests"]
        );
        self.0
            .lock()
            .unwrap()
            .push(format!("policy:{}", request.active_url()));
        Ok(())
    }
}

impl crate::ResponsePolicyService for UpgradeTrace {
    fn check_response(
        &self,
        _request: &Request,
        _info: &crate::ResponseInfo,
    ) -> Result<(), RequestError> {
        Ok(())
    }
}

impl crate::CookieService for UpgradeTrace {
    fn cookie_header(&self, _request: &Request) -> Result<Option<String>, RequestError> {
        Ok(None)
    }

    fn store_set_cookie(
        &self,
        _request: &Request,
        _values: &[HeaderValue],
    ) -> Result<(), RequestError> {
        Ok(())
    }
}

impl crate::ServiceWorkerService for UpgradeTrace {
    fn service_worker(
        &self,
        _request: &Request,
    ) -> Result<crate::ServiceWorkerDecision, RequestError> {
        Ok(crate::ServiceWorkerDecision::Network)
    }
}

impl CachePartitionService for UpgradeTrace {
    fn cache_partition(&self, _request: &Request) -> Result<String, RequestError> {
        Ok(String::new())
    }
}

impl crate::transport::Transport for UpgradeTrace {
    fn send(
        &self,
        hop: crate::api::request::ValidatedHop,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<crate::api::response::InternalResponse, RequestError>,
                > + Send,
        >,
    > {
        self.0
            .lock()
            .unwrap()
            .push(format!("transport:{}", hop.url));
        // This transport never opens a socket, even if an HTTP URL reaches it.
        let mut headers = reqwest::header::HeaderMap::new();
        let (status, body) = match hop.url.path() {
            "/start" => {
                headers.insert(
                    "location",
                    HeaderValue::from_static("http://app.test:80/final"),
                );
                (StatusCode::FOUND, Body::null())
            }
            "/final" => (StatusCode::OK, Body::from_bytes(b"secure body".to_vec())),
            path => panic!("unexpected fake transport path: {path}"),
        };
        let response = crate::api::response::InternalResponse::from_http_parts(
            status,
            headers,
            hop.url.to_string(),
            hop.request.context(),
            body,
            false,
            false,
        );
        Box::pin(async move { Ok(response) })
    }
}

#[test]
fn insecure_request_upgrade_precedes_initial_and_redirect_transport() {
    let trace = Arc::new(UpgradeTrace::default());
    let mut controller = RequestController::builder(Config::default())
        .with_browser_capabilities(trace.clone())
        .build()
        .unwrap();
    Arc::get_mut(&mut controller.inner)
        .expect("fresh controller has one owner")
        .scheduler = crate::scheduling::RequestScheduler::new(trace.clone(), 1, None);
    let document = crate::Url::parse("https://app.test/").unwrap();
    let mut environment = crate::FetchEnvironment::from_url(document.clone()).unwrap();
    environment.document_policy = Some(crate::DocumentPolicy {
        document_url: document,
        content_security_policies: vec!["upgrade-insecure-requests".into()],
        block_external_network: false,
        reporting_endpoints: Vec::new(),
    });
    let mut request = Request::get("http://app.test:80/start");
    request.set_environment(environment);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let response = runtime.block_on(controller.fetch(request)).unwrap();
    assert_eq!(response.url, "https://app.test/final");
    assert!(response.redirected);
    assert_eq!(
        runtime.block_on(response.body.bytes()).unwrap(),
        b"secure body"
    );
    assert_eq!(
        *trace.0.lock().unwrap(),
        [
            "policy:https://app.test/start",
            "transport:https://app.test/start",
            "policy:https://app.test/final",
            "transport:https://app.test/final",
        ]
    );
}

impl CachePartitionService for TestCachePartition {
    fn cache_partition(&self, _request: &Request) -> Result<String, RequestError> {
        Ok("controller-cache-test".into())
    }
}

impl NetworkObserver for EventLog {
    fn observe(&self, event: NetworkEvent) {
        self.0.lock().unwrap().push(event);
    }
}

#[test]
/// Verifies the convenience GET constructor sets Fetch defaults.
fn get_request_has_expected_defaults() {
    // The convenience constructor should create the most common browser request
    // without requiring callers to initialize every field manually.
    let request = Request::get("https://example.com");

    assert_eq!(request.method(), Method::GET);
    assert_eq!(request.url(), "https://example.com");
    assert!(request.headers().is_empty());
    assert!(request.body().is_none());
    assert_eq!(request.cache_mode(), CacheMode::Default);
}

#[test]
/// Verifies custom requests retain caller headers and body data.
fn custom_request_preserves_headers_and_body() {
    // Callers must also be able to construct non-GET requests with arbitrary
    // headers and binary request bodies.
    let mut headers = crate::Headers::new();
    headers
        .append(
            HeaderName::from_static("content-type"),
            HeaderValue::from_static("application/json"),
        )
        .unwrap();
    let mut request = Request::new("https://example.com/api", "POST").unwrap();
    for (name, value) in headers.iter() {
        request
            .append_header(name.clone(), value.parse().unwrap())
            .unwrap();
    }
    request
        .set_body(Some(Body::from_bytes(br#"{"ok":true}"#.to_vec())))
        .unwrap();
    request.set_cache_mode(CacheMode::NoStore);

    assert_eq!(request.method(), Method::POST);
    assert_eq!(
        request.headers().iter().next().unwrap().1,
        "application/json"
    );
    assert_eq!(
        request.body().unwrap(),
        &Body::from_bytes(br#"{"ok":true}"#.to_vec())
    );
    assert_eq!(request.cache_mode(), CacheMode::NoStore);
}

#[test]
/// Verifies default configuration provides usable pool and identity values.
fn default_config_sets_pool_and_identity() {
    // These defaults define the initial connection-management behavior used by
    // RequestController::builder.
    let config = Config::default();

    assert_eq!(config.pool_max_idle_per_host, 8);
    assert!(config.pool_idle_timeout.is_some());
    assert_eq!(config.user_agent.unwrap(), common::USER_AGENT);
}

#[test]
/// Verifies invalid URLs return typed validation errors.
fn invalid_urls_return_typed_errors() {
    // URL validation happens before reqwest is asked to perform network I/O,
    // so malformed input should produce a stable crate-level error variant.
    let runtime = tokio::runtime::Runtime::new().expect("Tokio runtime should initialize");
    let client = RequestController::builder(Config::default())
        .build()
        .expect("controller should initialize");

    let error = runtime
        .block_on(client.fetch(Request::get("not a URL")))
        .unwrap_err();

    assert!(matches!(error, RequestError::InvalidUrl(url) if url == "not a URL"));
}

#[test]
/// Verifies an already-aborted request performs no network work.
fn an_aborted_request_fails_before_network_work() {
    let runtime = tokio::runtime::Runtime::new().expect("Tokio runtime should initialize");
    let client = RequestController::builder(Config::default())
        .build()
        .expect("controller should initialize");
    let controller = AbortController::new();
    let mut request = Request::get("http://127.0.0.1:1");
    request.set_signal(controller.signal());
    controller.abort();

    let error = runtime.block_on(client.fetch(request)).unwrap_err();

    assert!(matches!(error, RequestError::Aborted));
}

#[test]
/// Verifies only-if-cached reports a miss without contacting the server.
fn only_if_cached_reports_a_cache_miss_without_network_access() {
    // OnlyIfCached is useful to callers that must avoid network access entirely;
    // an empty cache should fail immediately rather than attempting the URL.
    let runtime = tokio::runtime::Runtime::new().expect("Tokio runtime should initialize");
    let client = RequestController::builder(Config::default())
        .build()
        .expect("controller should initialize");
    let mut request = Request::get("http://127.0.0.1:1");
    request.set_cache_mode(CacheMode::OnlyIfCached);

    let error = runtime.block_on(client.fetch(request)).unwrap_err();

    assert!(matches!(error, RequestError::NetworkError));
}

#[test]
/// Verifies pre-exposure failures can be represented as Fetch network errors.
fn fetch_response_normalizes_cache_misses_to_network_error_response() {
    let runtime = tokio::runtime::Runtime::new().expect("Tokio runtime should initialize");
    let client = RequestController::builder(Config::default())
        .build()
        .expect("controller should initialize");
    let mut request = Request::get("http://127.0.0.1:1");
    request.set_cache_mode(CacheMode::OnlyIfCached);

    let response = runtime
        .block_on(client.fetch_response(request))
        .expect("network errors should be response-shaped");

    assert_eq!(response.response_type, ResponseType::Error);
    assert_eq!(response.status, 0);
    assert!(response.headers.is_empty());
    assert!(response.body.is_null());
}

#[test]
/// Verifies the controller fetches a resource from a local HTTP server.
fn can_fetch_resource_from_local_server() {
    // Keep the test deterministic and independent of DNS, internet access, and
    // external service availability.
    let listener = TcpListener::bind("127.0.0.1:0").expect("test server should bind");
    let address = format!(
        "http://{}",
        listener
            .local_addr()
            .expect("test server address should be available")
    );
    let server = thread::spawn(move || {
        let (mut stream, _) = listener
            .accept()
            .expect("test server should receive a request");
        let mut request = [0; 4096];
        let _ = stream
            .read(&mut request)
            .expect("test server should read the request");
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nlocal body",
            )
            .expect("test server should write the response");
    });

    let runtime = tokio::runtime::Runtime::new().expect("Tokio runtime should initialize");
    let client = RequestController::builder(Config::default())
        .build()
        .expect("controller should initialize");

    let response = runtime
        .block_on(client.fetch(Request::get(&address)))
        .expect("request should succeed");
    server.join().expect("test server should exit");

    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(
        runtime.block_on(response.body.bytes()).unwrap(),
        b"local body"
    );
}

#[test]
/// Verifies observers distinguish scheduling, transport, and completion.
fn observer_receives_network_lifecycle_events() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("test server should bind");
    let address = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let (mut stream, _) = listener
            .accept()
            .expect("test server should receive a request");
        let mut request = [0; 4096];
        let _ = stream
            .read(&mut request)
            .expect("test server should read request");
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .expect("test server should write response");
    });
    let events = Arc::new(EventLog::default());
    let client = RequestController::builder(Config::default())
        .with_cache_partition_service(Arc::new(TestCachePartition))
        .with_network_observer(events.clone())
        .build()
        .expect("controller should initialize");
    let runtime = tokio::runtime::Runtime::new().expect("Tokio runtime should initialize");
    let response = runtime
        .block_on(client.fetch(Request::get(&address)))
        .expect("request should succeed");
    server.join().expect("test server should exit");

    let events = events.0.lock().unwrap();
    let phases: Vec<_> = events.iter().map(|event| event.phase).collect();
    for phase in [
        NetworkPhase::Started,
        NetworkPhase::Prepared,
        NetworkPhase::CacheLookup,
        NetworkPhase::CacheMiss,
        NetworkPhase::QueueStarted,
        NetworkPhase::QueueAdmitted,
        NetworkPhase::TransportStarted,
        NetworkPhase::ResponseHeaders,
        NetworkPhase::ResponseFinalized,
        NetworkPhase::Completed,
    ] {
        assert!(phases.contains(&phase), "missing {phase:?}: {phases:?}");
    }
    assert!(events.windows(2).all(|pair| pair[0].at <= pair[1].at));
    assert!(
        events
            .iter()
            .any(|event| event.status == Some(response.status))
    );
}

#[test]
/// Verifies response metadata is available before streamed body bytes.
fn fetch_returns_headers_before_body_and_forwards_body_bytes() {
    // The server pauses after sending headers. A successful fetch call
    // therefore proves callers can inspect response metadata without waiting
    // for the complete body.
    let listener = TcpListener::bind("127.0.0.1:0").expect("test server should bind");
    let address = format!(
        "http://{}",
        listener
            .local_addr()
            .expect("test server address should be available")
    );
    let (headers_sent, headers_received) = mpsc::channel();
    let (send_body, receive_body) = mpsc::channel();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener
            .accept()
            .expect("test server should receive a request");
        let mut request = [0; 4096];
        let _ = stream
            .read(&mut request)
            .expect("test server should read the request");
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nX-Stream: yes\r\nConnection: close\r\n\r\n",
            )
            .expect("test server should write response headers");
        stream.flush().expect("test server should flush headers");
        headers_sent
            .send(())
            .expect("test should still be listening");
        receive_body.recv().expect("test should release the body");
        stream
            .write_all(b"hello world")
            .expect("test server should write response body");
    });

    let runtime = tokio::runtime::Runtime::new().expect("Tokio runtime should initialize");
    let client = RequestController::builder(Config::default())
        .build()
        .expect("controller should initialize");
    let mut response = runtime
        .block_on(client.fetch(Request::get(&address)))
        .expect("streaming request should succeed");

    headers_received
        .recv()
        .expect("server should have sent response headers");
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.headers.get("x-stream").unwrap(), "yes");
    assert!(!response.from_cache);

    send_body
        .send(())
        .expect("test server should receive release");
    let body = runtime.block_on(async {
        let mut body = Vec::new();
        while let Some(chunk) = response.body.next().await {
            body.extend_from_slice(&chunk.expect("body chunk should be valid"));
        }
        body
    });

    server.join().expect("test server should exit");
    assert_eq!(body, b"hello world");
}

#[test]
/// Verifies a completed background capture can satisfy the next request.
fn completed_background_capture_is_cached() {
    // The first response is streamed and fully consumed. Let its bounded
    // background capture reach completion before the following request.
    let listener = TcpListener::bind("127.0.0.1:0").expect("test server should bind");
    let address = format!(
        "http://{}",
        listener
            .local_addr()
            .expect("test server address should be available")
    );
    let server = thread::spawn(move || {
        let (mut stream, _) = listener
            .accept()
            .expect("test server should receive one request");
        let mut request = [0; 4096];
        let _ = stream
            .read(&mut request)
            .expect("test server should read the request");
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 17\r\nCache-Control: max-age=60\r\nConnection: close\r\n\r\nstreamed response",
            )
            .expect("test server should write response");
    });

    let runtime = tokio::runtime::Runtime::new().expect("Tokio runtime should initialize");
    let client = RequestController::builder(Config::default())
        .with_cache_partition_service(Arc::new(TestCachePartition))
        .build()
        .expect("controller should initialize");
    let (first, second) = runtime.block_on(async {
        let mut first = client
            .fetch(Request::get(&address))
            .await
            .expect("first streaming request should succeed");
        let mut first_body = Vec::new();
        while let Some(chunk) = first.body.next().await {
            first_body.extend_from_slice(&chunk.expect("first body chunk should be valid"));
        }
        let second = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let mut probe = Request::get(&address);
                probe.set_cache_mode(CacheMode::ForceCache);
                match client.fetch(probe).await {
                    Ok(response) if response.from_cache => break response,
                    Ok(response) => {
                        let _ = response.body.bytes().await;
                        tokio::task::yield_now().await;
                    }
                    Err(RequestError::NetworkError | RequestError::Transport(_)) => {
                        tokio::task::yield_now().await
                    }
                    Err(error) => panic!("cache probe failed unexpectedly: {error}"),
                }
            }
        })
        .await
        .expect("background body capture should finish within five seconds");
        (first_body, second)
    });

    server.join().expect("test server should exit");
    assert_eq!(first, b"streamed response");
    assert!(second.from_cache);
    let second_body = runtime.block_on(async {
        let mut body = Vec::new();
        let mut second = second;
        while let Some(chunk) = second.body.next().await {
            body.extend_from_slice(&chunk.expect("cached body chunk should be valid"));
        }
        body
    });
    assert_eq!(second_body, b"streamed response");
}
