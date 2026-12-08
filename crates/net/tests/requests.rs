//! Request construction and transport-facing integration tests.

mod common;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use common::{TestServer, runtime};
use net::{
    AbortController, Body, CacheMode, CachePartitionService, Config, CookieService,
    FetchEnvironment, Request, RequestController, RequestError, RequestMode, RequestPolicyService,
    ResponseInfo, ResponsePolicyService, SchemeProviders, ServiceWorkerDecision,
    ServiceWorkerRefusal, ServiceWorkerResponse, ServiceWorkerService, ServiceWorkersMode,
};
use sha2::{Digest, Sha256};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

struct NoopServices;

impl RequestPolicyService for NoopServices {
    fn check_request(&self, _request: &Request) -> Result<(), RequestError> {
        panic!("builder must not invoke services")
    }
}

impl ResponsePolicyService for NoopServices {
    fn check_response(&self, _request: &Request, _info: &ResponseInfo) -> Result<(), RequestError> {
        panic!("builder must not invoke services")
    }
}

impl CookieService for NoopServices {
    fn cookie_header(&self, _request: &Request) -> Result<Option<String>, RequestError> {
        panic!("builder must not invoke services")
    }

    fn store_set_cookie(
        &self,
        _request: &Request,
        _values: &[net::HeaderValue],
    ) -> Result<(), RequestError> {
        panic!("builder must not invoke services")
    }
}

impl ServiceWorkerService for NoopServices {
    fn service_worker(&self, _request: &Request) -> Result<ServiceWorkerDecision, RequestError> {
        panic!("builder must not invoke services")
    }
}

impl CachePartitionService for NoopServices {
    fn cache_partition(&self, _request: &Request) -> Result<String, RequestError> {
        panic!("builder must not invoke services")
    }
}

struct RecordingServices {
    intercept: bool,
    cache_partition: String,
    request_checks: AtomicUsize,
    response_checks: AtomicUsize,
    cookie_reads: AtomicUsize,
    cookie_writes: AtomicUsize,
    worker_checks: AtomicUsize,
    cache_partitions: AtomicUsize,
}

#[derive(Default)]
struct UpgradingServices {
    fail_upgrade: bool,
    checked_urls: Mutex<Vec<String>>,
    worker_urls: Mutex<Vec<String>>,
    cache_partitions: AtomicUsize,
}

impl RequestPolicyService for UpgradingServices {
    fn upgrade_insecure_request(
        &self,
        _request: &Request,
        target: &net::Url,
    ) -> Result<Option<net::Url>, RequestError> {
        if self.fail_upgrade {
            return Err(RequestError::UnsupportedFeature("insecure upgrade"));
        }
        if target.scheme() != "http" {
            return Ok(None);
        }
        let mut upgraded = target.clone();
        upgraded.set_scheme("https").unwrap();
        Ok(Some(upgraded))
    }

    fn check_request(&self, request: &Request) -> Result<(), RequestError> {
        self.checked_urls
            .lock()
            .unwrap()
            .push(request.active_url().to_owned());
        Ok(())
    }
}

impl ResponsePolicyService for UpgradingServices {
    fn check_response(&self, _request: &Request, _info: &ResponseInfo) -> Result<(), RequestError> {
        Ok(())
    }
}

impl CookieService for UpgradingServices {
    fn cookie_header(&self, _request: &Request) -> Result<Option<String>, RequestError> {
        panic!("upgraded request must stop at service-worker selection")
    }

    fn store_set_cookie(
        &self,
        _request: &Request,
        _values: &[net::HeaderValue],
    ) -> Result<(), RequestError> {
        panic!("upgraded request must stop at service-worker selection")
    }
}

impl ServiceWorkerService for UpgradingServices {
    fn service_worker(&self, request: &Request) -> Result<ServiceWorkerDecision, RequestError> {
        self.worker_urls
            .lock()
            .unwrap()
            .push(request.active_url().to_owned());
        Ok(ServiceWorkerDecision::Refused(
            ServiceWorkerRefusal::Rejected,
        ))
    }
}

impl CachePartitionService for UpgradingServices {
    fn cache_partition(&self, _request: &Request) -> Result<String, RequestError> {
        self.cache_partitions.fetch_add(1, Ordering::SeqCst);
        panic!("upgraded request must stop at service-worker selection")
    }
}

impl RecordingServices {
    fn new(intercept: bool) -> Self {
        Self::with_cache_partition(intercept, "recording")
    }

    fn with_cache_partition(intercept: bool, cache_partition: impl Into<String>) -> Self {
        Self {
            intercept,
            cache_partition: cache_partition.into(),
            request_checks: AtomicUsize::new(0),
            response_checks: AtomicUsize::new(0),
            cookie_reads: AtomicUsize::new(0),
            cookie_writes: AtomicUsize::new(0),
            worker_checks: AtomicUsize::new(0),
            cache_partitions: AtomicUsize::new(0),
        }
    }

    fn total_calls(&self) -> usize {
        [
            &self.request_checks,
            &self.response_checks,
            &self.cookie_reads,
            &self.cookie_writes,
            &self.worker_checks,
            &self.cache_partitions,
        ]
        .into_iter()
        .map(|counter| counter.load(Ordering::SeqCst))
        .sum()
    }
}

impl RequestPolicyService for RecordingServices {
    fn check_request(&self, _request: &Request) -> Result<(), RequestError> {
        self.request_checks.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

impl ResponsePolicyService for RecordingServices {
    fn check_response(&self, _request: &Request, _info: &ResponseInfo) -> Result<(), RequestError> {
        self.response_checks.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

impl CookieService for RecordingServices {
    fn cookie_header(&self, _request: &Request) -> Result<Option<String>, RequestError> {
        self.cookie_reads.fetch_add(1, Ordering::SeqCst);
        Ok(None)
    }

    fn store_set_cookie(
        &self,
        _request: &Request,
        _values: &[net::HeaderValue],
    ) -> Result<(), RequestError> {
        self.cookie_writes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

impl ServiceWorkerService for RecordingServices {
    fn service_worker(&self, _request: &Request) -> Result<ServiceWorkerDecision, RequestError> {
        self.worker_checks.fetch_add(1, Ordering::SeqCst);
        Ok(if self.intercept {
            ServiceWorkerDecision::Refused(ServiceWorkerRefusal::Rejected)
        } else {
            ServiceWorkerDecision::Network
        })
    }
}

impl CachePartitionService for RecordingServices {
    fn cache_partition(&self, _request: &Request) -> Result<String, RequestError> {
        self.cache_partitions.fetch_add(1, Ordering::SeqCst);
        Ok(self.cache_partition.clone())
    }
}

#[test]
fn controller_builder_supports_all_capability_combinations() {
    RequestController::builder(Config::default())
        .build()
        .unwrap();
    let capabilities = Arc::new(NoopServices);
    RequestController::builder(Config::default())
        .with_request_policy(capabilities.clone())
        .with_response_policy(capabilities.clone())
        .with_cookie_service(capabilities.clone())
        .with_service_worker_service(capabilities.clone())
        .with_cache_partition_service(capabilities.clone())
        .build()
        .unwrap();
    RequestController::builder(Config::default())
        .with_browser_capabilities(capabilities.clone())
        .build()
        .unwrap();
    RequestController::builder(Config::default())
        .with_scheme_providers(SchemeProviders::new())
        .build()
        .unwrap();
    RequestController::builder(Config::default())
        .with_browser_capabilities(capabilities)
        .with_scheme_providers(SchemeProviders::new())
        .build()
        .unwrap();
}

#[test]
fn insecure_target_upgrade_precedes_request_checks_and_all_http_side_effects() {
    let services = Arc::new(UpgradingServices::default());
    let controller = RequestController::builder(Config::default())
        .with_browser_capabilities(services.clone())
        .build()
        .unwrap();
    let mut request = Request::get("http://cdn.test/app.js");
    request.set_environment(
        FetchEnvironment::from_url(net::Url::parse("https://app.test/page").unwrap()).unwrap(),
    );

    assert!(matches!(
        runtime().block_on(controller.fetch(request)),
        Err(RequestError::ServiceWorkerRefused(
            ServiceWorkerRefusal::Rejected
        ))
    ));
    assert_eq!(
        services.checked_urls.lock().unwrap().as_slice(),
        ["https://cdn.test/app.js"]
    );
    assert_eq!(
        services.worker_urls.lock().unwrap().as_slice(),
        ["https://cdn.test/app.js"]
    );
    assert_eq!(services.cache_partitions.load(Ordering::SeqCst), 0);
}

#[test]
fn failed_insecure_upgrade_stops_before_browser_or_network_side_effects() {
    let services = Arc::new(UpgradingServices {
        fail_upgrade: true,
        ..UpgradingServices::default()
    });
    let controller = RequestController::builder(Config::default())
        .with_browser_capabilities(services.clone())
        .build()
        .unwrap();
    let mut request = Request::get("http://127.0.0.1:0/unreachable");
    request.set_environment(
        FetchEnvironment::from_url(net::Url::parse("https://app.test/page").unwrap()).unwrap(),
    );

    let error = runtime().block_on(controller.fetch(request)).unwrap_err();

    assert!(matches!(
        error,
        RequestError::UnsupportedFeature("insecure upgrade")
    ));
    assert!(services.checked_urls.lock().unwrap().is_empty());
    assert!(services.worker_urls.lock().unwrap().is_empty());
    assert_eq!(services.cache_partitions.load(Ordering::SeqCst), 0);
}

#[test]
fn body_consumption_propagates_a_post_header_transport_error() {
    let server = TestServer::start(1, |_| {
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nshort\r\n"
            .to_vec()
    });
    let controller = RequestController::builder(Config::default())
        .build()
        .unwrap();

    let error = runtime().block_on(async {
        let response = controller.fetch(Request::get(server.url())).await.unwrap();
        response.body.bytes().await.unwrap_err()
    });

    server.join();
    assert!(matches!(error, RequestError::Transport(_)));
}

#[test]
fn aborting_while_waiting_for_response_headers_is_typed() {
    let request_received = Arc::new(AtomicBool::new(false));
    let release_response = Arc::new(AtomicBool::new(false));
    let server_received = Arc::clone(&request_received);
    let server_release = Arc::clone(&release_response);
    let server = TestServer::start(1, move |_| {
        server_received.store(true, Ordering::SeqCst);
        while !server_release.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_vec()
    });
    let controller = RequestController::builder(Config::default())
        .build()
        .unwrap();
    let abort = AbortController::new();
    let mut request = Request::get(server.url());
    request.set_signal(abort.signal());

    let error = runtime().block_on(async {
        let fetch = tokio::spawn({
            let controller = controller.clone();
            async move { controller.fetch(request).await }
        });
        while !request_received.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
        abort.abort();
        fetch.await.unwrap().unwrap_err()
    });

    release_response.store(true, Ordering::SeqCst);
    server.join();
    assert!(matches!(error, RequestError::Aborted));
}

#[test]
fn http_head_response_has_a_null_zero_length_body() {
    let server = TestServer::start(1, |wire_request| {
        assert!(wire_request.starts_with("HEAD / HTTP/1.1"));
        b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 5\r\nConnection: close\r\n\r\n"
            .to_vec()
    });
    let controller = RequestController::builder(Config::default())
        .build()
        .unwrap();

    let response = runtime()
        .block_on(controller.fetch(Request::new(server.url(), "HEAD").unwrap()))
        .unwrap();

    server.join();
    assert!(response.body.is_null());
    assert_eq!(response.body.length(), Some(0));
}

#[test]
fn malformed_redirect_location_fails_before_following_a_target() {
    let server = TestServer::start(1, |_| {
        b"HTTP/1.1 302 Found\r\nLocation: http://[::1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            .to_vec()
    });
    let controller = RequestController::builder(Config::default())
        .build()
        .unwrap();

    let error = runtime()
        .block_on(controller.fetch(Request::get(server.url())))
        .unwrap_err();

    server.join();
    assert!(matches!(error, RequestError::RedirectFailure));
}

#[test]
fn cors_approved_response_keeps_a_later_body_stream_failure_typed() {
    let server = TestServer::start(1, |_| {
        b"HTTP/1.1 200 OK\r\nAccess-Control-Allow-Origin: https://client.test\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nshort\r\n"
            .to_vec()
    });
    let services = Arc::new(RecordingServices::new(false));
    let controller = RequestController::builder(Config::default())
        .with_browser_capabilities(services.clone())
        .build()
        .unwrap();
    let mut request = Request::get(server.url());
    request.set_environment(
        FetchEnvironment::from_url(reqwest::Url::parse("https://client.test/page").unwrap())
            .unwrap(),
    );

    let error = runtime().block_on(async {
        let response = controller.fetch(request).await.unwrap();
        assert_eq!(response.response_type, net::ResponseType::Cors);
        response.body.bytes().await.unwrap_err()
    });

    server.join();
    assert!(matches!(error, RequestError::Transport(_)));
    assert_eq!(services.response_checks.load(Ordering::SeqCst), 1);
}

#[test]
fn unsupported_schemes_are_rejected_without_network_io() {
    let controller = RequestController::builder(Config::default())
        .build()
        .unwrap();
    let error = runtime()
        .block_on(controller.fetch(Request::get("ftp://example.test/file")))
        .unwrap_err();

    assert!(matches!(error, RequestError::UnsupportedScheme(scheme) if scheme == "ftp"));
}

#[test]
fn data_urls_are_decoded_without_network_io() {
    let controller = RequestController::builder(Config::default())
        .build()
        .unwrap();
    let response = runtime()
        .block_on(controller.fetch(Request::get("data:text/plain,hello%20world")))
        .unwrap();

    assert_eq!(response.status, 200);
    assert_eq!(response.url, "data:text/plain,hello%20world");
    assert_eq!(response.headers.get("content-type").unwrap(), "text/plain");
    assert_eq!(
        runtime().block_on(response.body.bytes()).unwrap(),
        b"hello world"
    );
}

#[test]
fn provider_backed_schemes_fail_with_typed_missing_capabilities() {
    let controller = RequestController::builder(Config::default())
        .build()
        .unwrap();
    for (url, provider) in [
        ("blob:https://example.test/id", "blob"),
        ("file:///tmp/page.html", "file"),
        ("byui://welcome", "byui page"),
    ] {
        let error = runtime()
            .block_on(controller.fetch(Request::get(url)))
            .unwrap_err();
        assert!(matches!(error, RequestError::MissingProvider(name) if name == provider));
    }
}

#[test]
fn non_cacheable_post_requests_are_sent_each_time() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let hits = Arc::new(AtomicUsize::new(0));
    let observed_hits = Arc::clone(&hits);
    let server = TestServer::start(2, move |_| {
        observed_hits.fetch_add(1, Ordering::SeqCst);
        b"HTTP/1.1 200 OK\r\nCache-Control: max-age=60\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_vec()
    });
    let controller = RequestController::builder(Config::default())
        .build()
        .unwrap();

    runtime().block_on(async {
        let mut request = Request::get(server.url());
        request.set_method("POST").unwrap();
        request
            .set_body(Some(Body::from_bytes(b"payload".to_vec())))
            .unwrap();
        controller
            .fetch(request.try_clone().unwrap())
            .await
            .unwrap();
        controller.fetch(request).await.unwrap();
    });

    server.join();
    assert_eq!(hits.load(Ordering::SeqCst), 2);
}

#[test]
fn browser_context_without_request_policy_fails_before_network_io() {
    let mut request = Request::get("https://remote.test/data");
    request.set_environment(
        FetchEnvironment::from_url(reqwest::Url::parse("https://client.test/").unwrap()).unwrap(),
    );
    let error = runtime()
        .block_on(
            RequestController::builder(Config::default())
                .build()
                .unwrap()
                .fetch(request),
        )
        .unwrap_err();
    assert!(matches!(
        error,
        RequestError::UnsupportedFeature("request policy service")
    ));
}

#[test]
fn browser_context_fails_closed_when_a_required_capability_is_missing() {
    let capabilities = Arc::new(NoopServices);
    let controllers = [
        (
            RequestController::builder(Config::default())
                .with_request_policy(capabilities.clone())
                .with_cookie_service(capabilities.clone())
                .with_service_worker_service(capabilities.clone())
                .with_cache_partition_service(capabilities.clone())
                .build()
                .unwrap(),
            "response policy service",
        ),
        (
            RequestController::builder(Config::default())
                .with_request_policy(capabilities.clone())
                .with_response_policy(capabilities.clone())
                .with_service_worker_service(capabilities.clone())
                .with_cache_partition_service(capabilities.clone())
                .build()
                .unwrap(),
            "cookie service",
        ),
        (
            RequestController::builder(Config::default())
                .with_request_policy(capabilities.clone())
                .with_response_policy(capabilities.clone())
                .with_cookie_service(capabilities.clone())
                .with_service_worker_service(capabilities.clone())
                .build()
                .unwrap(),
            "cache partition service",
        ),
        (
            RequestController::builder(Config::default())
                .with_request_policy(capabilities.clone())
                .with_response_policy(capabilities.clone())
                .with_cookie_service(capabilities.clone())
                .with_cache_partition_service(capabilities)
                .build()
                .unwrap(),
            "service-worker service",
        ),
    ];

    for (controller, missing) in controllers {
        let mut request = Request::get("http://127.0.0.1:0/");
        request.set_environment(
            FetchEnvironment::from_url(reqwest::Url::parse("https://client.test/").unwrap())
                .unwrap(),
        );
        let error = runtime().block_on(controller.fetch(request)).unwrap_err();
        assert!(
            matches!(&error, RequestError::UnsupportedFeature(feature) if *feature == missing),
            "missing {missing} returned {error:?}"
        );
    }
}

#[test]
fn service_worker_bypass_allows_an_http_browser_request_without_worker_service() {
    let server = TestServer::start(1, |_| {
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_vec()
    });
    let services = Arc::new(RecordingServices::new(false));
    let controller = RequestController::builder(Config::default())
        .with_request_policy(services.clone())
        .with_response_policy(services.clone())
        .with_cookie_service(services.clone())
        .with_cache_partition_service(services.clone())
        .build()
        .unwrap();
    let mut request = Request::get(server.url());
    request.set_environment(
        FetchEnvironment::from_url(reqwest::Url::parse(request.url()).unwrap()).unwrap(),
    );
    request.set_service_workers_mode(ServiceWorkersMode::None);

    let response = runtime().block_on(controller.fetch(request)).unwrap();

    server.join();
    assert_eq!(runtime().block_on(response.body.bytes()).unwrap(), b"ok");
    assert_eq!(services.worker_checks.load(Ordering::SeqCst), 0);
    assert_eq!(services.cache_partitions.load(Ordering::SeqCst), 1);
}

#[test]
fn empty_cache_partition_preserves_only_if_cached_without_network_io() {
    let server = TestServer::start(1, |_| {
        panic!("only-if-cached with an empty partition must not reach transport")
    });
    let services = Arc::new(RecordingServices::with_cache_partition(false, ""));
    let controller = RequestController::builder(Config::default())
        .with_browser_capabilities(services.clone())
        .build()
        .unwrap();
    let mut request = Request::get(server.url());
    request.set_environment(
        FetchEnvironment::from_url(reqwest::Url::parse(request.url()).unwrap()).unwrap(),
    );
    request.set_mode(RequestMode::SameOrigin).unwrap();
    request.set_cache_mode(CacheMode::OnlyIfCached);

    let error = runtime().block_on(controller.fetch(request)).unwrap_err();

    server.join();
    assert!(matches!(error, RequestError::NetworkError));
    assert_eq!(services.cache_partitions.load(Ordering::SeqCst), 1);
}

#[test]
fn cached_browser_response_is_rechecked_before_exposure() {
    struct RejectCached;
    impl RequestPolicyService for RejectCached {
        fn check_request(&self, _request: &Request) -> Result<(), RequestError> {
            Ok(())
        }
    }
    impl ResponsePolicyService for RejectCached {
        fn check_response(
            &self,
            _request: &Request,
            info: &ResponseInfo,
        ) -> Result<(), RequestError> {
            if info.from_cache {
                Err(RequestError::UnsupportedFeature("cached response policy"))
            } else {
                Ok(())
            }
        }
    }
    impl CookieService for RejectCached {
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
    impl ServiceWorkerService for RejectCached {
        fn service_worker(
            &self,
            _request: &Request,
        ) -> Result<ServiceWorkerDecision, RequestError> {
            Ok(ServiceWorkerDecision::Network)
        }
    }
    impl CachePartitionService for RejectCached {
        fn cache_partition(&self, _request: &Request) -> Result<String, RequestError> {
            Ok("cache-check".into())
        }
    }

    let server = TestServer::start(1, |_| {
        b"HTTP/1.1 200 OK\r\nCache-Control: max-age=60\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_vec()
    });
    let controller = RequestController::builder(Config::default())
        .with_browser_capabilities(std::sync::Arc::new(RejectCached))
        .build()
        .unwrap();
    let mut request = Request::get(server.url());
    request.set_mode(RequestMode::SameOrigin).unwrap();
    request.set_environment(
        FetchEnvironment::from_url(reqwest::Url::parse(&server.url()).unwrap()).unwrap(),
    );
    request.set_cache_mode(CacheMode::OnlyIfCached);
    let runtime = runtime();
    let error = runtime.block_on(async {
        let mut initial_request = request.try_clone().unwrap();
        initial_request.set_cache_mode(CacheMode::Default);
        let response = controller.fetch(initial_request).await.unwrap();
        response.body.bytes().await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                match controller.fetch(request.try_clone().unwrap()).await {
                    Err(error @ RequestError::UnsupportedFeature("cached response policy")) => {
                        break error;
                    }
                    Err(RequestError::NetworkError) => tokio::task::yield_now().await,
                    Ok(_) => panic!("only-if-cached response must not bypass the cache policy"),
                    Err(error) => panic!("cache probe failed unexpectedly: {error}"),
                }
            }
        })
        .await
        .expect("cached response policy should be rechecked within five seconds")
    });
    server.join();
    assert!(matches!(
        error,
        RequestError::UnsupportedFeature("cached response policy")
    ));
}

#[test]
fn rejected_http_response_does_not_store_cookies_or_enter_cache() {
    struct RejectFirstResponse {
        response_checks: AtomicUsize,
        cookie_writes: AtomicUsize,
    }

    impl RequestPolicyService for RejectFirstResponse {
        fn check_request(&self, _request: &Request) -> Result<(), RequestError> {
            Ok(())
        }
    }

    impl ResponsePolicyService for RejectFirstResponse {
        fn check_response(
            &self,
            _request: &Request,
            _info: &ResponseInfo,
        ) -> Result<(), RequestError> {
            if self.response_checks.fetch_add(1, Ordering::SeqCst) == 0 {
                Err(RequestError::UnsupportedFeature("response policy"))
            } else {
                Ok(())
            }
        }
    }

    impl CookieService for RejectFirstResponse {
        fn cookie_header(&self, _request: &Request) -> Result<Option<String>, RequestError> {
            Ok(None)
        }

        fn store_set_cookie(
            &self,
            _request: &Request,
            _values: &[net::HeaderValue],
        ) -> Result<(), RequestError> {
            self.cookie_writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    impl ServiceWorkerService for RejectFirstResponse {
        fn service_worker(
            &self,
            _request: &Request,
        ) -> Result<ServiceWorkerDecision, RequestError> {
            Ok(ServiceWorkerDecision::Network)
        }
    }

    impl CachePartitionService for RejectFirstResponse {
        fn cache_partition(&self, _request: &Request) -> Result<String, RequestError> {
            Ok("response-rejection".into())
        }
    }

    let network_hits = Arc::new(AtomicUsize::new(0));
    let observed_hits = network_hits.clone();
    let server = TestServer::start(2, move |_| {
        observed_hits.fetch_add(1, Ordering::SeqCst);
        b"HTTP/1.1 200 OK\r\nCache-Control: max-age=60\r\nSet-Cookie: sid=accepted\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_vec()
    });
    let services = Arc::new(RejectFirstResponse {
        response_checks: AtomicUsize::new(0),
        cookie_writes: AtomicUsize::new(0),
    });
    let controller = RequestController::builder(Config::default())
        .with_browser_capabilities(services.clone())
        .build()
        .unwrap();
    let mut request = Request::get(server.url());
    request.set_environment(
        FetchEnvironment::from_url(reqwest::Url::parse(&server.url()).unwrap()).unwrap(),
    );
    request.set_credentials_mode(net::CredentialsMode::Include);

    let first = runtime().block_on(controller.fetch(request.try_clone().unwrap()));
    assert!(matches!(
        first,
        Err(RequestError::UnsupportedFeature("response policy"))
    ));

    let response = runtime().block_on(controller.fetch(request)).unwrap();
    assert_eq!(runtime().block_on(response.body.bytes()).unwrap(), b"ok");
    server.join();

    assert_eq!(network_hits.load(Ordering::SeqCst), 2);
    assert_eq!(services.response_checks.load(Ordering::SeqCst), 2);
    assert_eq!(services.cookie_writes.load(Ordering::SeqCst), 1);
}

#[test]
fn unsupported_request_features_fail_before_browser_service_or_network_side_effects() {
    let mut priority = Request::get("http://127.0.0.1:0/");
    priority.set_priority(net::RequestPriority::High);

    let mut keepalive = Request::get("http://127.0.0.1:0/");
    keepalive.set_keepalive(true);

    let mut navigation = Request::get("http://127.0.0.1:0/");
    navigation.set_mode(net::RequestMode::Navigate).unwrap();

    for (request, feature) in [
        (priority, "priority scheduling"),
        (keepalive, "keepalive lifetime"),
        (navigation, "navigation fetch"),
    ] {
        let services = Arc::new(RecordingServices::new(false));
        let controller = RequestController::builder(Config::default())
            .with_browser_capabilities(services.clone())
            .build()
            .unwrap();

        let error = runtime().block_on(controller.fetch(request)).unwrap_err();

        assert!(matches!(error, RequestError::UnsupportedFeature(name) if name == feature));
        assert_eq!(
            services.total_calls(),
            0,
            "{feature} must fail before services"
        );
    }
}

#[test]
fn integrity_verifies_before_exposure_and_rejects_mismatches_without_cache_storage() {
    let server = TestServer::start(1, |_| {
        b"HTTP/1.1 200 OK\r\nCache-Control: max-age=60\r\nContent-Length: 8\r\nConnection: close\r\n\r\nverified".to_vec()
    });
    let controller = RequestController::builder(Config::default())
        .build()
        .unwrap();
    let integrity = format!("sha256-{}", STANDARD.encode(Sha256::digest(b"verified")));
    let mut request = Request::get(server.url());
    request.set_integrity(Some(integrity));
    let response = runtime().block_on(controller.fetch(request)).unwrap();
    assert_eq!(
        runtime().block_on(response.body.bytes()).unwrap(),
        b"verified"
    );
    server.join();

    let server = TestServer::start(1, |_| {
        b"HTTP/1.1 200 OK\r\nCache-Control: max-age=60\r\nContent-Length: 8\r\nConnection: close\r\n\r\nverified".to_vec()
    });
    let mut request = Request::get(server.url());
    request.set_integrity(Some(format!(
        "sha256-{}",
        STANDARD.encode(Sha256::digest(b"different"))
    )));
    let error = runtime().block_on(controller.fetch(request.try_clone().unwrap()));
    assert!(matches!(error, Err(RequestError::IntegrityMismatch)));

    request.set_cache_mode(CacheMode::OnlyIfCached);
    let error = runtime().block_on(controller.fetch(request));
    assert!(matches!(error, Err(RequestError::NetworkError)));
    server.join();
}

#[test]
fn integrity_body_limit_rejects_before_exposure() {
    let server = TestServer::start(1, |_| {
        b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\nverified".to_vec()
    });
    let config = Config {
        max_integrity_body_size: 7,
        ..Config::default()
    };
    let controller = RequestController::builder(config).build().unwrap();
    let mut request = Request::get(server.url());
    request.set_integrity(Some(format!(
        "sha256-{}",
        STANDARD.encode(Sha256::digest(b"verified"))
    )));
    let error = runtime().block_on(controller.fetch(request));
    server.join();
    assert!(matches!(
        error,
        Err(RequestError::IntegrityBodyTooLarge { limit: 7 })
    ));
}

#[test]
fn service_worker_refusal_fails_before_cache_cookie_or_transport_work() {
    let services = Arc::new(RecordingServices::new(true));
    let controller = RequestController::builder(Config::default())
        .with_browser_capabilities(services.clone())
        .build()
        .unwrap();

    let error = runtime()
        .block_on(controller.fetch(Request::get("http://127.0.0.1:0/")))
        .unwrap_err();

    assert!(matches!(
        error,
        RequestError::ServiceWorkerRefused(ServiceWorkerRefusal::Rejected)
    ));
    assert_eq!(services.request_checks.load(Ordering::SeqCst), 1);
    assert_eq!(services.worker_checks.load(Ordering::SeqCst), 1);
    assert_eq!(services.response_checks.load(Ordering::SeqCst), 0);
    assert_eq!(services.cookie_reads.load(Ordering::SeqCst), 0);
    assert_eq!(services.cookie_writes.load(Ordering::SeqCst), 0);
    assert_eq!(services.cache_partitions.load(Ordering::SeqCst), 0);
}

#[test]
fn service_worker_response_uses_response_policy_without_http_side_effects() {
    struct WorkerResponseServices {
        response_checks: AtomicUsize,
        cookie_reads: AtomicUsize,
        cookie_writes: AtomicUsize,
        cache_partitions: AtomicUsize,
    }

    impl RequestPolicyService for WorkerResponseServices {
        fn check_request(&self, _request: &Request) -> Result<(), RequestError> {
            Ok(())
        }
    }

    impl ResponsePolicyService for WorkerResponseServices {
        fn check_response(
            &self,
            _request: &Request,
            _info: &ResponseInfo,
        ) -> Result<(), RequestError> {
            self.response_checks.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    impl CookieService for WorkerResponseServices {
        fn cookie_header(&self, _request: &Request) -> Result<Option<String>, RequestError> {
            self.cookie_reads.fetch_add(1, Ordering::SeqCst);
            Ok(None)
        }

        fn store_set_cookie(
            &self,
            _request: &Request,
            _values: &[net::HeaderValue],
        ) -> Result<(), RequestError> {
            self.cookie_writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    impl ServiceWorkerService for WorkerResponseServices {
        fn service_worker(
            &self,
            _request: &Request,
        ) -> Result<ServiceWorkerDecision, RequestError> {
            Ok(ServiceWorkerDecision::Response(Box::new(
                ServiceWorkerResponse {
                    url: reqwest::Url::parse("https://worker.test/app/data").unwrap(),
                    status: 200,
                    status_text: Some("Worker OK".into()),
                    headers: vec![
                        (
                            "content-type".parse().unwrap(),
                            "text/plain".parse().unwrap(),
                        ),
                        (
                            "set-cookie".parse().unwrap(),
                            "sid=must-not-store".parse().unwrap(),
                        ),
                    ],
                    media_type: Some("text/plain".parse().unwrap()),
                    origin: net::Origin::parse("https://worker.test").unwrap(),
                    body: net::SchemeBody::Bytes(b"offline".to_vec()),
                },
            )))
        }
    }

    impl CachePartitionService for WorkerResponseServices {
        fn cache_partition(&self, _request: &Request) -> Result<String, RequestError> {
            self.cache_partitions.fetch_add(1, Ordering::SeqCst);
            Ok("must-not-use".into())
        }
    }

    let services = Arc::new(WorkerResponseServices {
        response_checks: AtomicUsize::new(0),
        cookie_reads: AtomicUsize::new(0),
        cookie_writes: AtomicUsize::new(0),
        cache_partitions: AtomicUsize::new(0),
    });
    let controller = RequestController::builder(Config::default())
        .with_browser_capabilities(services.clone())
        .build()
        .unwrap();
    let mut request = Request::get("https://worker.test/app/data");
    request.set_environment(
        FetchEnvironment::from_url(reqwest::Url::parse("https://worker.test/app/").unwrap())
            .unwrap(),
    );
    let response = runtime().block_on(controller.fetch(request)).unwrap();

    assert_eq!(response.status, 200);
    assert_eq!(response.status_text, "Worker OK");
    assert_eq!(
        runtime().block_on(response.body.bytes()).unwrap(),
        b"offline"
    );
    assert!(!response.headers.has("set-cookie"));
    assert_eq!(services.response_checks.load(Ordering::SeqCst), 1);
    assert_eq!(services.cookie_reads.load(Ordering::SeqCst), 0);
    assert_eq!(services.cookie_writes.load(Ordering::SeqCst), 0);
    assert_eq!(services.cache_partitions.load(Ordering::SeqCst), 0);
}

#[test]
fn relative_urls_resolve_against_the_client_environment_and_invalid_joins_fail() {
    let server = TestServer::start(1, |request| {
        assert!(request.starts_with("GET /base/image.png HTTP"));
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_vec()
    });
    let services = Arc::new(RecordingServices::new(false));
    let controller = RequestController::builder(Config::default())
        .with_browser_capabilities(services)
        .build()
        .unwrap();
    let environment = FetchEnvironment::from_url(
        reqwest::Url::parse(&format!("{}/base/page.html", server.url())).unwrap(),
    )
    .unwrap();
    let mut relative = Request::get("image.png");
    relative.set_environment(environment.clone());

    let response = runtime().block_on(controller.fetch(relative)).unwrap();
    assert_eq!(runtime().block_on(response.body.bytes()).unwrap(), b"ok");
    server.join();

    let mut invalid = Request::get("http://[::1");
    invalid.set_environment(environment);
    assert!(matches!(
        runtime().block_on(controller.fetch(invalid)),
        Err(RequestError::InvalidUrl(url)) if url == "http://[::1"
    ));
}

#[test]
fn connection_refusal_is_a_typed_transport_error() {
    let controller = RequestController::builder(Config::default())
        .build()
        .unwrap();

    assert!(matches!(
        runtime().block_on(controller.fetch(Request::get("http://127.0.0.1:0/"))),
        Err(RequestError::Transport(_))
    ));
}

#[test]
fn same_origin_mode_rejects_a_cross_origin_http_response_before_exposure() {
    let server = TestServer::start(1, |_| {
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_vec()
    });
    let services = Arc::new(RecordingServices::new(false));
    let controller = RequestController::builder(Config::default())
        .with_browser_capabilities(services)
        .build()
        .unwrap();
    let port = reqwest::Url::parse(&server.url()).unwrap().port().unwrap();
    let mut request = Request::get(server.url());
    request.set_mode(net::RequestMode::SameOrigin).unwrap();
    request.set_environment(
        FetchEnvironment::from_url(
            reqwest::Url::parse(&format!("http://localhost:{port}/")).unwrap(),
        )
        .unwrap(),
    );

    let error = runtime().block_on(controller.fetch(request)).unwrap_err();
    server.join();

    assert!(matches!(error, RequestError::SameOriginViolation));
}

#[test]
fn policy_metadata_without_client_origin_still_requires_browser_authorization() {
    let mut request = Request::get("data:text/plain,restricted");
    request.set_environment(FetchEnvironment {
        document_policy: Some(net::DocumentPolicy {
            document_url: net::Url::parse("https://client.test/").unwrap(),
            content_security_policies: vec!["default-src 'none'".into()],
            block_external_network: false,
            reporting_endpoints: Vec::new(),
        }),
        ..FetchEnvironment::default()
    });
    let result = runtime().block_on(
        RequestController::builder(Config::default())
            .build()
            .unwrap()
            .fetch(request),
    );
    assert!(matches!(
        result,
        Err(RequestError::UnsupportedFeature("request policy service"))
    ));
}
