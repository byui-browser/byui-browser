//! Pooled connections across the short-lived runtimes browser callers use.

use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use net::{CacheMode, Config, Request, RequestController};

/// Serves `requests` keep-alive responses, reusing connections, and counts
/// accepted connections.
fn keep_alive_server(requests: usize) -> (String, Arc<AtomicUsize>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let connections = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&connections);
    let server = thread::spawn(move || {
        let mut served = 0;
        while served < requests {
            let (mut stream, _) = listener.accept().unwrap();
            counted.fetch_add(1, Ordering::SeqCst);
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut pending = Vec::new();
            let mut buffer = [0; 1024];
            while served < requests {
                while !pending.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(count) => pending.extend_from_slice(&buffer[..count]),
                    }
                }
                let Some(end) = pending.windows(4).position(|window| window == b"\r\n\r\n") else {
                    break; // The client closed this connection; accept another.
                };
                pending.drain(..end + 4);
                served += 1;
                let body = format!("response {served}");
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{body}",
                    body.len()
                );
                if stream.write_all(response.as_bytes()).is_err() {
                    break;
                }
            }
        }
    });
    (url, connections, server)
}

#[test]
fn pooled_connections_survive_the_runtime_that_opened_them() {
    let (url, connections, server) = keep_alive_server(2);
    let controller = RequestController::builder(Config::default())
        .build()
        .unwrap();
    let fetch = |controller: &RequestController| {
        // Each request runs on its own runtime that is dropped afterwards,
        // as script downloads, fetch(), and XHR do.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let mut request = Request::get(url.as_str());
            request.set_cache_mode(CacheMode::NoStore);
            let response = controller.fetch(request).await?;
            response.body.bytes().await
        })
    };

    let first = fetch(&controller).expect("first request succeeds");
    // Give the client a moment to return the idle connection to its pool.
    thread::sleep(Duration::from_millis(50));
    let second = fetch(&controller).expect("a request after the first runtime dropped succeeds");

    server.join().unwrap();
    assert_eq!(first, b"response 1");
    assert_eq!(second, b"response 2");
    assert_eq!(
        connections.load(Ordering::SeqCst),
        1,
        "the connection was reused"
    );
}
