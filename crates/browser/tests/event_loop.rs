//! Script loading and the per-page event loop, against a loopback fixture
//! server (no external network): parser script ordering, document
//! lifecycle events, `document.currentScript`, dynamically inserted scripts,
//! timers, intervals, and animation frames.

use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use browser::{BrowserRuntime, PageSession};
use webapis::{AlertSink, ConsoleSink, DocumentReadyState};

struct Quiet;

impl ConsoleSink for Quiet {
    fn log(&self, _message: &str) {}
}

impl AlertSink for Quiet {
    fn alert(&self, _message: &str) {}
}

/// Serves `routes` (path, content type, body) on a loopback port until the
/// returned flag is set. Unknown paths answer 404.
fn serve(
    routes: &'static [(&'static str, &'static str, &'static str)],
) -> (String, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = Arc::clone(&stop);
    thread::spawn(move || {
        while !stopped.load(Ordering::Relaxed) {
            let mut stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(2));
                    continue;
                }
                Err(error) => panic!("accept failed: {error}"),
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut bytes = Vec::new();
            let mut buffer = [0; 1024];
            while !bytes.windows(4).any(|window| window == b"\r\n\r\n") {
                let count = stream.read(&mut buffer).unwrap_or(0);
                if count == 0 {
                    break;
                }
                bytes.extend_from_slice(&buffer[..count]);
            }
            let request = String::from_utf8_lossy(&bytes);
            let path = request
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or("/");
            let response = match routes.iter().find(|(route, _, _)| *route == path) {
                Some((_, content_type, body)) => format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nCache-Control: no-store\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                ),
                None => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_owned(),
            };
            let _ = stream.write_all(response.as_bytes());
        }
    });
    (base, stop)
}

const PAGE: &str = r#"<!doctype html>
<html><head>
<script id="first">
var log = '';
function note(entry) { log = log + entry + ','; }
note('state:' + document.readyState);
note('current:' + document.currentScript.getAttribute('id'));
document.addEventListener('readystatechange', function () { note('rsc:' + document.readyState); });
document.addEventListener('DOMContentLoaded', function () { note('dcl:' + document.readyState); });
window.addEventListener('DOMContentLoaded', function (event) { note('window-dcl:' + (event.target === document)); });
window.addEventListener('load', function () {
  note('load:' + document.readyState);
  var late = document.createElement('script');
  late.src = '/late.js';
  late.onload = function () { note('late-onload'); };
  document.body.appendChild(late);
});
window.addEventListener('pageshow', function (event) { note('pageshow:' + event.persisted); });
</script>
<script src="/deferred.js" defer></script>
<script src="/async.js" async></script>
<script src="/blocking.js"></script>
<script type="application/ld+json">{"never": "runs"}</script>
</head><body>
<div id="holder"></div>
<script>
var inline = document.createElement('script');
inline.text = "note('inline-sync:' + (document.currentScript === inline))";
document.body.appendChild(inline);
note('after-inline');
var dyn = document.createElement('script');
dyn.src = 'dyn.js';
dyn.addEventListener('load', function () { note('dyn-load'); });
document.body.insertBefore(dyn, document.getElementById('holder'));
var bad = document.createElement('script');
bad.src = '/missing.js';
bad.onerror = function () { note('bad-error'); };
document.body.appendChild(bad);
document.getElementById('holder').innerHTML = "<script>note('innerhtml-ran')<\/script>";
</script>
</body></html>"#;

const LATE: &str = r#"
note('late-run');
queueMicrotask(function () { note('micro'); });
setTimeout(function () {
  note('t1');
  setTimeout(function () { note('t2'); }, 5);
}, 5);
var cancelled = setTimeout(function () { note('cancelled-ran'); }, 1);
clearTimeout(cancelled);
var ticks = 0;
var interval = setInterval(function () {
  ticks++;
  note('iv' + ticks);
  if (ticks === 3) { clearInterval(interval); }
}, 1);
var frame = requestAnimationFrame(function () { note('never-frame'); });
cancelAnimationFrame(frame);
requestAnimationFrame(function (time) {
  note('raf:' + (typeof time));
  requestAnimationFrame(function () { note('raf2'); });
});
"#;

static ROUTES: &[(&str, &str, &str)] = &[
    ("/page", "text/html", PAGE),
    (
        "/blocking.js",
        "text/javascript",
        "note('blocking:' + document.readyState + ':' + (document.currentScript !== null));",
    ),
    (
        "/deferred.js",
        "text/javascript",
        "note('deferred:' + document.readyState);",
    ),
    ("/async.js", "text/javascript", "note('async');"),
    (
        "/dyn.js",
        "text/javascript",
        "note('dyn-run:' + (document.currentScript === dyn));",
    ),
    ("/late.js", "text/javascript", LATE),
];

fn open(base: &str) -> PageSession {
    let runtime = BrowserRuntime::in_memory();
    let controller = runtime.request_controller(None);
    let address = format!("{base}/page");
    let page = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(browser::load_page(&controller, &address))
        .expect("fixture page loads");
    runtime
        .open_page(
            &page,
            Arc::new(Quiet),
            Arc::new(Quiet),
            controller,
            runtime.security_context_for_url(&page.url),
        )
        .expect("page session opens")
}

fn log(session: &PageSession) -> Vec<String> {
    match session.evaluate_script("log").unwrap() {
        js::Value::String(log) => log
            .split(',')
            .filter(|entry| !entry.is_empty())
            .map(str::to_owned)
            .collect(),
        other => panic!("unexpected log value {other:?}"),
    }
}

fn position(log: &[String], entry: &str) -> usize {
    log.iter()
        .position(|item| item == entry)
        .unwrap_or_else(|| panic!("{entry} missing from {log:?}"))
}

#[test]
fn scripts_lifecycle_events_and_event_loop_run_in_html_order() {
    let (base, stop) = serve(ROUTES);
    let session = open(&base);
    assert!(session.initial_script_errors().is_empty());
    assert_eq!(session.ready_state(), DocumentReadyState::Complete);

    let booted = log(&session);
    // Parser scripts, lifecycle events, and the scripts inserted while
    // loading (which delay `load`) run in HTML order.
    let expected_prefix = [
        "state:loading",
        "current:first",
        "blocking:loading:true",
        "inline-sync:true",
        "after-inline",
        "rsc:interactive",
        "deferred:interactive",
        "dcl:interactive",
        "window-dcl:true",
        "async",
    ];
    assert_eq!(
        &booted[..expected_prefix.len()],
        expected_prefix,
        "{booted:?}"
    );
    assert!(position(&booted, "dyn-run:true") < position(&booted, "dyn-load"));
    assert!(position(&booted, "dyn-load") < position(&booted, "rsc:complete"));
    assert!(position(&booted, "bad-error") < position(&booted, "rsc:complete"));
    let tail = &booted[position(&booted, "rsc:complete")..];
    assert_eq!(tail, ["rsc:complete", "load:complete", "pageshow:false"]);
    assert!(!booted.iter().any(|entry| entry == "innerhtml-ran"));
    assert_eq!(
        session.evaluate_script("document.currentScript").unwrap(),
        js::Value::Null
    );

    // The script inserted by the load handler downloads in the background
    // and runs, with its timers and frames, as the event loop turns.
    assert!(session.next_task_deadline().is_some());
    session.run_until_idle(Duration::from_secs(5)).unwrap();
    assert_eq!(
        session.next_task_deadline(),
        None,
        "the page should go idle: {:?}",
        log(&session)
    );
    let settled = log(&session);
    let late = &settled[booted.len()..];
    assert_eq!(&late[..3], ["late-run", "micro", "late-onload"], "{late:?}");
    for (before, after) in [
        ("t1", "t2"),
        ("iv1", "iv2"),
        ("iv2", "iv3"),
        ("raf:number", "raf2"),
    ] {
        assert!(
            position(late, before) < position(late, after),
            "{before} should precede {after}: {late:?}"
        );
    }
    for absent in ["iv4", "cancelled-ran", "never-frame", "innerhtml-ran"] {
        assert!(!late.iter().any(|entry| entry == absent), "{late:?}");
    }
    stop.store(true, Ordering::Relaxed);
}

#[test]
fn timers_wait_for_their_delay_before_running() {
    let runtime = BrowserRuntime::in_memory();
    let session = runtime
        .open_page_session(
            "<script>var fired = ''; setTimeout(function () { fired += 'slow'; }, 60); \
             setTimeout(function () { fired += 'fast,'; }, 0);</script>",
            Arc::new(Quiet),
            Arc::new(Quiet),
            runtime.request_controller(None),
            runtime.security_context_for_url("https://example.com/"),
        )
        .unwrap();
    assert_eq!(session.run_pending_tasks().unwrap(), 1);
    assert_eq!(
        session.evaluate_script("fired").unwrap(),
        js::Value::String("fast,".into())
    );
    let deadline = session
        .next_task_deadline()
        .expect("the slow timer is pending");
    assert!(deadline > std::time::Instant::now());
    session.run_until_idle(Duration::from_secs(2)).unwrap();
    assert_eq!(
        session.evaluate_script("fired").unwrap(),
        js::Value::String("fast,slow".into())
    );
}
