//! Header behavior and transport-boundary integration tests.

mod common;

use std::sync::{Arc, Mutex};

use common::{TestServer, runtime};
use net::{
    Body, CacheMode, CachePartitionService, Config, CookieService, CredentialsMode,
    FetchEnvironment, Referrer, ReferrerPolicy, Request, RequestController, RequestError,
    RequestMode, RequestPolicyService, ResponseInfo, ResponsePolicyService, ResponseType,
    ServiceWorkerDecision, ServiceWorkerService,
};
use reqwest::{
    StatusCode,
    header::{HeaderName, HeaderValue},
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

#[test]
fn fetch_sends_headers_and_body_to_a_local_server() {
    let server = TestServer::start(1, |request| {
        assert!(request.contains("x-test: integration"));
        assert!(request.ends_with("request body"));
        b"HTTP/1.1 201 Created\r\nContent-Length: 7\r\nConnection: close\r\n\r\ncreated".to_vec()
    });

    let mut request = Request::get(server.url());
    request.set_method("POST").unwrap();
    request
        .set_header(
            HeaderName::from_static("x-test"),
            HeaderValue::from_static("integration"),
        )
        .unwrap();
    request
        .set_body(Some(Body::from_bytes(b"request body".to_vec())))
        .unwrap();
    request.set_cache_mode(CacheMode::NoStore);

    let controller = RequestController::builder(Config::default())
        .build()
        .unwrap();
    let response = runtime().block_on(controller.fetch(request)).unwrap();

    server.join();
    assert_eq!(response.status, StatusCode::CREATED);
    assert_eq!(
        runtime().block_on(response.body.bytes()).unwrap(),
        b"created"
    );
    assert!(!response.from_cache);
}

#[test]
fn generated_request_header_channels_do_not_mutate_caller_headers() {
    struct ChannelServices;

    impl RequestPolicyService for ChannelServices {
        fn check_request(&self, request: &Request) -> Result<(), RequestError> {
            assert!(!request.headers().has("origin"));
            assert!(!request.headers().has("referer"));
            assert!(!request.headers().has("cookie"));
            assert!(!request.headers().has("content-type"));
            Ok(())
        }

        fn generated_request_headers(
            &self,
            _request: &Request,
            _target: &net::Url,
        ) -> Result<net::Headers, RequestError> {
            net::Headers::try_from_strings([("accept-language", "en-US")])
        }
    }

    impl ResponsePolicyService for ChannelServices {
        fn check_response(
            &self,
            _request: &Request,
            _info: &ResponseInfo,
        ) -> Result<(), RequestError> {
            Ok(())
        }
    }

    impl CookieService for ChannelServices {
        fn cookie_header(&self, _request: &Request) -> Result<Option<String>, RequestError> {
            Ok(Some("sid=internal".into()))
        }

        fn store_set_cookie(
            &self,
            _request: &Request,
            _values: &[net::HeaderValue],
        ) -> Result<(), RequestError> {
            Ok(())
        }
    }

    impl ServiceWorkerService for ChannelServices {
        fn service_worker(
            &self,
            _request: &Request,
        ) -> Result<ServiceWorkerDecision, RequestError> {
            Ok(ServiceWorkerDecision::Network)
        }
    }

    impl CachePartitionService for ChannelServices {
        fn cache_partition(&self, _request: &Request) -> Result<String, RequestError> {
            Ok("header-channel-test".into())
        }
    }

    let server = TestServer::start(1, |wire_request| {
        assert!(wire_request.contains("origin: http://client.test"));
        assert!(wire_request.contains("referer: http://client.test/source"));
        assert!(wire_request.contains("cookie: sid=internal"));
        assert!(wire_request.contains("content-type: text/plain;charset=UTF-8"));
        assert!(wire_request.contains("accept-language: en-US"));
        b"HTTP/1.1 200 OK\r\nAccess-Control-Allow-Origin: http://client.test\r\nAccess-Control-Allow-Credentials: true\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_vec()
    });
    let mut request = Request::new(server.url(), "POST").unwrap();
    request.set_environment(
        FetchEnvironment::from_url(reqwest::Url::parse("http://client.test/source").unwrap())
            .unwrap(),
    );
    request.set_credentials_mode(CredentialsMode::Include);
    request.set_referrer(
        Referrer::Url(reqwest::Url::parse("http://client.test/source").unwrap()),
        ReferrerPolicy::UnsafeUrl,
    );
    request
        .set_body(Some(Body::from_text("request body")))
        .unwrap();
    request.set_cache_mode(CacheMode::NoStore);
    assert!(request.headers().is_empty());

    let controller = RequestController::builder(Config::default())
        .with_browser_capabilities(Arc::new(ChannelServices))
        .build()
        .unwrap();
    let response = runtime()
        .block_on(controller.fetch(request.try_clone().unwrap()))
        .unwrap();
    server.join();

    assert_eq!(runtime().block_on(response.body.bytes()).unwrap(), b"ok");
    assert!(request.headers().is_empty());
}

#[test]
fn configured_user_agent_is_sent_to_the_server() {
    let server = TestServer::start(1, |request| {
        assert!(request.contains("user-agent: test-browser/1.0"));
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_vec()
    });

    let config = Config {
        user_agent: Some(HeaderValue::from_static("test-browser/1.0")),
        ..Config::default()
    };
    let controller = RequestController::builder(config).build().unwrap();
    let response = runtime().block_on(controller.fetch(Request::get(server.url())));

    server.join();
    assert_eq!(
        runtime().block_on(response.unwrap().body.bytes()).unwrap(),
        b"ok"
    );
}

#[test]
fn configured_accept_language_is_sent_to_the_server() {
    let server = TestServer::start(1, |request| {
        assert!(request.contains("accept-language: fr-CA,fr;q=0.9"));
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_vec()
    });
    let config = Config {
        accept_language: Some(HeaderValue::from_static("fr-CA,fr;q=0.9")),
        ..Config::default()
    };
    let controller = RequestController::builder(config).build().unwrap();
    let response = runtime().block_on(controller.fetch(Request::get(server.url())));

    server.join();
    assert_eq!(
        runtime().block_on(response.unwrap().body.bytes()).unwrap(),
        b"ok"
    );
}

#[test]
fn caller_accept_language_overrides_the_transport_default() {
    let server = TestServer::start(1, |request| {
        assert!(request.contains("accept-language: de-DE,de;q=0.9"));
        assert!(!request.contains("accept-language: fr-CA,fr;q=0.9"));
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_vec()
    });
    let config = Config {
        accept_language: Some(HeaderValue::from_static("fr-CA,fr;q=0.9")),
        ..Config::default()
    };
    let controller = RequestController::builder(config).build().unwrap();
    let mut request = Request::get(server.url());
    request
        .set_header(
            HeaderName::from_static("accept-language"),
            HeaderValue::from_static("de-DE,de;q=0.9"),
        )
        .unwrap();

    let response = runtime().block_on(controller.fetch(request)).unwrap();

    server.join();
    assert_eq!(runtime().block_on(response.body.bytes()).unwrap(), b"ok");
}

#[test]
fn default_config_sends_an_accept_language() {
    let server = TestServer::start(1, |request| {
        assert!(request.contains("accept-language: "));
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_vec()
    });
    let controller = RequestController::builder(Config::default())
        .build()
        .unwrap();
    runtime()
        .block_on(controller.fetch(Request::get(server.url())))
        .unwrap();
    server.join();
}

#[test]
fn cross_origin_fetch_exposes_only_cors_allowed_headers() {
    let server = TestServer::start(1, |_| {
        b"HTTP/1.1 200 OK\r\nAccess-Control-Allow-Origin: https://client.test\r\nAccess-Control-Expose-Headers: x-visible\r\nX-Visible: yes\r\nX-Secret: hidden\r\nSet-Cookie: sid=secret\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_vec()
    });
    let mut request = Request::get(server.url());
    request.set_environment(
        FetchEnvironment::from_url(reqwest::Url::parse("https://client.test/").unwrap()).unwrap(),
    );
    let response = runtime()
        .block_on(
            RequestController::builder(Config::default())
                .with_browser_capabilities(Arc::new(TestServices))
                .build()
                .unwrap()
                .fetch(request),
        )
        .unwrap();
    server.join();
    assert_eq!(response.response_type, ResponseType::Cors);
    assert_eq!(response.status, 200);
    assert_eq!(response.headers.get("x-visible").unwrap(), "yes");
    assert!(!response.headers.has("x-secret"));
    assert!(!response.headers.has("set-cookie"));
    assert_eq!(runtime().block_on(response.body.bytes()).unwrap(), b"ok");
}

#[test]
fn cross_origin_no_cors_fetch_is_opaque() {
    let server = TestServer::start(1, |_| {
        b"HTTP/1.1 200 OK\r\nX-Secret: hidden\r\nContent-Length: 6\r\nConnection: close\r\n\r\nsecret".to_vec()
    });
    let mut request = Request::get(server.url());
    request.set_environment(
        FetchEnvironment::from_url(reqwest::Url::parse("https://client.test/").unwrap()).unwrap(),
    );
    request.set_mode(RequestMode::NoCors).unwrap();
    let response = runtime()
        .block_on(
            RequestController::builder(Config::default())
                .with_browser_capabilities(Arc::new(TestServices))
                .build()
                .unwrap()
                .fetch(request),
        )
        .unwrap();
    server.join();
    assert_eq!(response.response_type, ResponseType::Opaque);
    assert_eq!(response.status, 0);
    assert!(response.url.is_empty());
    assert!(response.headers.is_empty());
    assert!(response.body.is_null());
}

#[test]
fn browser_services_own_cookie_and_raw_response_header_decisions() {
    struct CookieServices(Arc<Mutex<Vec<String>>>);

    impl RequestPolicyService for CookieServices {
        fn check_request(&self, _request: &Request) -> Result<(), RequestError> {
            Ok(())
        }
    }

    impl ResponsePolicyService for CookieServices {
        fn check_response(
            &self,
            _request: &Request,
            info: &ResponseInfo,
        ) -> Result<(), RequestError> {
            assert_eq!(info.headers.get("set-cookie").unwrap(), "sid=new");
            assert_eq!(info.headers.get_set_cookie(), ["sid=new", "theme=dark"]);
            Ok(())
        }
    }

    impl CookieService for CookieServices {
        fn cookie_header(&self, _request: &Request) -> Result<Option<String>, RequestError> {
            Ok(Some("sid=old".into()))
        }

        fn store_set_cookie(
            &self,
            _request: &Request,
            values: &[net::HeaderValue],
        ) -> Result<(), RequestError> {
            self.0.lock().unwrap().extend(
                values
                    .iter()
                    .map(|value| value.to_str().unwrap().to_owned()),
            );
            Ok(())
        }
    }

    impl ServiceWorkerService for CookieServices {
        fn service_worker(
            &self,
            _request: &Request,
        ) -> Result<ServiceWorkerDecision, RequestError> {
            Ok(ServiceWorkerDecision::Network)
        }
    }

    impl CachePartitionService for CookieServices {
        fn cache_partition(&self, _request: &Request) -> Result<String, RequestError> {
            Ok("cookie-test".into())
        }
    }

    let server = TestServer::start(1, |request| {
        assert!(request.contains("cookie: sid=old"));
        b"HTTP/1.1 200 OK\r\nSet-Cookie: sid=new\r\nSet-Cookie: theme=dark\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_vec()
    });
    let stored = Arc::new(Mutex::new(Vec::new()));
    let services = Arc::new(CookieServices(stored.clone()));
    let mut request = Request::get(server.url());
    request.set_environment(
        FetchEnvironment::from_url(reqwest::Url::parse(&server.url()).unwrap()).unwrap(),
    );
    request.set_cache_mode(CacheMode::NoStore);
    let response = runtime()
        .block_on(
            RequestController::builder(Config::default())
                .with_browser_capabilities(services)
                .build()
                .unwrap()
                .fetch(request),
        )
        .unwrap();
    server.join();
    assert_eq!(runtime().block_on(response.body.bytes()).unwrap(), b"ok");
    assert!(!response.headers.has("set-cookie"));
    assert_eq!(
        &*stored.lock().unwrap(),
        &["sid=new".to_owned(), "theme=dark".to_owned()]
    );
}

#[test]
fn default_request_advertises_decoded_encodings_and_an_accept_by_destination() {
    // "decoded body", gzip-compressed.
    const GZIP: &[u8] = b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x02\xff\x4b\x49\x4d\xce\x4f\x49\x4d\x51\x48\xca\x4f\xa9\x04\x00\x81\x21\x6f\xed\x0c\x00\x00\x00";
    let captured = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&captured);
    let server = TestServer::start(2, move |request| {
        sink.lock().unwrap().push(request.to_ascii_lowercase());
        let mut response = format!(
            "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            GZIP.len()
        )
        .into_bytes();
        response.extend_from_slice(GZIP);
        response
    });
    let controller = RequestController::builder(Config::default())
        .with_browser_capabilities(Arc::new(TestServices))
        .build()
        .unwrap();
    let mut style = Request::get(format!("{}/s.css", server.url()));
    style.set_destination(net::RequestDestination::Style);
    style.set_cache_mode(CacheMode::NoStore);
    let mut caller_accept = Request::get(format!("{}/data", server.url()));
    caller_accept.set_cache_mode(CacheMode::NoStore);
    caller_accept
        .set_header(
            HeaderName::from_static("accept"),
            HeaderValue::from_static("application/json"),
        )
        .unwrap();
    for request in [style, caller_accept] {
        let response = runtime().block_on(controller.fetch(request)).unwrap();
        assert_eq!(
            runtime().block_on(response.body.bytes()).unwrap(),
            b"decoded body"
        );
    }
    server.join();

    let requests = captured.lock().unwrap();
    assert_eq!(requests.len(), 2);
    for request in requests.iter() {
        let encodings = request
            .lines()
            .find_map(|line| line.strip_prefix("accept-encoding: "))
            .expect("accept-encoding sent");
        for encoding in ["gzip", "deflate", "br", "zstd"] {
            assert!(encodings.contains(encoding), "missing {encoding}");
        }
    }
    let style_request = requests
        .iter()
        .find(|r| r.starts_with("get /s.css"))
        .unwrap();
    assert!(style_request.contains("\r\naccept: text/css,*/*;q=0.1\r\n"));
    let data_request = requests
        .iter()
        .find(|r| r.starts_with("get /data"))
        .unwrap();
    assert!(data_request.contains("\r\naccept: application/json\r\n"));
    assert!(!data_request.contains("accept: */*"));
}
