//! Style sheets and images that change while a page runs, against a
//! loopback fixture server (no external network): `<link>` and `<img>`
//! `load`/`error` events, links scripts insert, `media` switched in a
//! link's `onload` handler, and the live style sheet list the renderer
//! draws with.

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
use webapis::{AlertSink, ConsoleSink};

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

/// The pattern google.com uses for its header style sheet: a `media=print`
/// link that its `onload` handler switches to `all`.
const PAGE: &str = r#"<!doctype html>
<html><head>
<script>
var log = '';
function note(entry) { log = log + entry + ','; }
window.addEventListener('load', function () { note('window-load'); });
</script>
<link id="ogb_ss" rel="stylesheet" media="print" href="/css/header.css">
<script>{const l = document.getElementById('ogb_ss');
if (l) { l.onload = () => { note('link-load'); l.media = 'all'; }; l.removeAttribute('id'); }}
</script>
<link id="gone" rel="stylesheet" href="/missing.css">
<script>document.getElementById('gone').onerror = function () { note('link-error'); };</script>
</head><body>
<a id="gmail">Gmail</a>
<img id="pic" src="/pic.png"><img id="broken" src="/broken.png">
<script>
document.getElementById('pic').onload = function () { note('img-load'); };
document.getElementById('broken').onerror = function () { note('img-error'); };
</script>
</body></html>"#;

static ROUTES: &[(&str, &str, &str)] = &[
    ("/page", "text/html", PAGE),
    (
        "/css/header.css",
        "text/css",
        "#gmail { display: inline-block; color: rgb(10, 20, 30) }",
    ),
    (
        "/css/late.css",
        "text/css",
        "@import 'base.css'; #gmail { color: rgb(40, 50, 60); background-image: url(img/a.png) }",
    ),
    ("/css/base.css", "text/css", "#gmail { margin-left: 7px }"),
    ("/pic.png", "image/png", "not really a png"),
    ("/other.png", "image/png", "not really a png either"),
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

fn eval(session: &PageSession, source: &str) -> String {
    session
        .evaluate_script(source)
        .unwrap_or_else(|error| panic!("{source}: {error}"))
        .to_string()
}

#[test]
fn a_print_link_switched_to_all_in_onload_restyles_before_window_load() {
    let (base, stop) = serve(ROUTES);
    let session = open(&base);
    assert!(session.initial_script_errors().is_empty());
    assert_eq!(
        eval(&session, "log"),
        "link-load,link-error,img-load,img-error,window-load,"
    );
    assert_eq!(
        eval(
            &session,
            "getComputedStyle(document.getElementById('gmail')).color"
        ),
        "rgb(10, 20, 30)"
    );
    let sheets = session.rendering_stylesheets().expect("live style sheets");
    assert!(
        sheets
            .iter()
            .any(|sheet| sheet.starts_with("#gmail { display: inline-block")),
        "the header sheet applies unwrapped: {sheets:?}"
    );
    assert!(!sheets.iter().any(|sheet| sheet.contains("@media print")));
    stop.store(true, Ordering::Relaxed);
}

#[test]
fn inserted_links_load_through_the_event_loop_with_imports_and_absolute_urls() {
    let (base, stop) = serve(ROUTES);
    let session = open(&base);
    eval(
        &session,
        "var late = document.createElement('link'); late.rel = 'stylesheet';\
         late.href = '/css/late.css'; late.onload = function () { note('late-load'); };\
         document.head.appendChild(late);\
         var bad = document.createElement('link'); bad.rel = 'stylesheet';\
         bad.href = '/css/none.css'; bad.onerror = function () { note('late-error'); };\
         document.head.appendChild(bad); 0",
    );
    session.run_until_idle(Duration::from_secs(5)).unwrap();
    let log = eval(&session, "log");
    assert!(log.ends_with("window-load,late-load,late-error,"), "{log}");
    assert_eq!(
        eval(
            &session,
            "var s = getComputedStyle(document.getElementById('gmail')); s.color + ' ' + s.marginLeft"
        ),
        "rgb(40, 50, 60) 7px"
    );
    let sheets = session.rendering_stylesheets().unwrap();
    assert!(
        sheets
            .iter()
            .any(|sheet| sheet.contains(&format!("url(\"{base}/css/img/a.png\")"))),
        "url()s resolve against the sheet: {sheets:?}"
    );
    // Removing the link removes its sheet.
    eval(&session, "late.remove(); 0");
    assert_eq!(
        eval(
            &session,
            "getComputedStyle(document.getElementById('gmail')).color"
        ),
        "rgb(10, 20, 30)"
    );
    stop.store(true, Ordering::Relaxed);
}

#[test]
fn style_elements_cssom_edits_and_images_set_by_scripts_update_the_live_page() {
    let (base, stop) = serve(ROUTES);
    let session = open(&base);
    let before = session.rendering_stylesheets().unwrap();
    eval(
        &session,
        "var style = document.createElement('style'); style.textContent = '#gmail { color: red }';\
         document.head.appendChild(style); style.sheet.insertRule('#gmail { margin-top: 3px }', 1); 0",
    );
    let after = session.rendering_stylesheets().unwrap();
    assert_eq!(after.len(), before.len() + 1);
    assert_eq!(
        after.last().map(String::as_str),
        Some("#gmail { color: red }\n#gmail { margin-top: 3px }")
    );
    eval(&session, "style.sheet.disabled = true; 0");
    assert_eq!(session.rendering_stylesheets().unwrap(), before);

    eval(
        &session,
        "var img = document.createElement('img'); img.onload = function () { note('new-img-load'); };\
         img.src = '/other.png'; var reused = document.createElement('img');\
         reused.onload = function () { note('reused-load'); }; reused.src = '/pic.png'; 0",
    );
    session.run_until_idle(Duration::from_secs(5)).unwrap();
    let log = eval(&session, "log");
    assert!(log.contains("new-img-load"), "{log}");
    assert!(log.contains("reused-load"), "{log}");
    stop.store(true, Ordering::Relaxed);
}

#[test]
fn hand_built_pages_keep_their_fixed_style_sheets() {
    let runtime = BrowserRuntime::in_memory();
    let controller = runtime.request_controller(None);
    let page = browser::Page {
        url: "https://example.test/".into(),
        html: "<p id=p>text</p><script>document.body.appendChild(document.createElement('style')).textContent = 'p { color: red }';</script>".into(),
        stylesheets: vec!["p { color: rgb(1, 2, 3) }".into()],
        scripts: Vec::new(),
        resources: Default::default(),
    };
    let session = runtime
        .open_page(
            &page,
            Arc::new(Quiet),
            Arc::new(Quiet),
            controller,
            runtime.security_context_for_url(&page.url),
        )
        .unwrap();
    assert_eq!(session.rendering_stylesheets(), None);
    assert_eq!(
        eval(
            &session,
            "getComputedStyle(document.getElementById('p')).color"
        ),
        "rgb(1, 2, 3)"
    );
}
