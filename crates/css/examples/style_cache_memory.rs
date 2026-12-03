//! Measures live heap allocations retained by the stylesheet and inline caches.
//!
//! Run `cargo run -p css --release --example style_cache_memory` for the
//! built-in workload, or append `-- page.html sheet.css [sheet.css ...]` to
//! measure local fixtures. Results are allocator-requested bytes, excluding
//! allocator overhead, transient allocations, and process RSS.

use std::alloc::{GlobalAlloc, Layout, System};
use std::fmt::Write as _;
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::{env, fs};

struct CountingAllocator;

static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

// This benchmark delegates pointer operations to System and tracks the
// requested layout sizes. The browser and CSS library use their usual allocator.
#[allow(unsafe_code)]
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: The caller supplies a valid allocation layout.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            LIVE_BYTES.fetch_add(layout.size(), Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: The caller pairs this pointer with its original layout.
        unsafe { System.dealloc(ptr, layout) };
        LIVE_BYTES.fetch_sub(layout.size(), Relaxed);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: The caller supplies a live pointer, its old layout, and a valid new size.
        let ptr = unsafe { System.realloc(ptr, layout, new_size) };
        if !ptr.is_null() {
            LIVE_BYTES.fetch_sub(layout.size(), Relaxed);
            LIVE_BYTES.fetch_add(new_size, Relaxed);
        }
        ptr
    }
}

fn workload() -> (String, Vec<String>) {
    let mut html = String::from("<main>");
    let mut css = String::new();
    for index in 0..12_000 {
        writeln!(
            css,
            "main > .card-{index} {{ color: rebeccapurple; padding: 1px 2px; }}"
        )
        .unwrap();
    }
    for index in 0..4_000 {
        let style = if index % 2 == 0 {
            "margin: 2px; font-weight: bold".to_owned()
        } else {
            format!("margin: 1px 2px; width: {index}px")
        };
        writeln!(html, "<p class='card-{index}' style='{style}'>Text</p>").unwrap();
    }
    html.push_str("</main>");
    (html, vec![css])
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut paths = env::args_os().skip(1);
    let (html, sources) = if let Some(html_path) = paths.next() {
        let sources = paths
            .map(fs::read_to_string)
            .collect::<Result<Vec<_>, _>>()?;
        if sources.is_empty() {
            return Err("provide at least one stylesheet with the HTML fixture".into());
        }
        (fs::read_to_string(html_path)?, sources)
    } else {
        workload()
    };
    let dom = html::parse_raw_html(html);
    let sheets: Vec<_> = sources
        .iter()
        .map(|source| css::parse_stylesheet(source))
        .collect();
    drop(sources);

    // Warm lazy process-wide state, including the user-agent stylesheet.
    drop(black_box(css::style_document(&dom, &sheets)));
    let baseline = LIVE_BYTES.load(Relaxed);
    let cache = css::prepare_style_cache(&sheets);
    let compiled = LIVE_BYTES.load(Relaxed);
    for _ in 0..2 {
        drop(black_box(css::style_document_with_cache(
            &dom,
            &sheets,
            &cache,
            Default::default(),
            Default::default(),
        )));
    }
    let warmed = LIVE_BYTES.load(Relaxed);
    drop(cache);
    let released = LIVE_BYTES.load(Relaxed);

    let rule_count: usize = sheets.iter().map(|sheet| sheet.rules.len()).sum();
    println!(
        "{} stylesheet rules, {} DOM nodes",
        rule_count,
        dom.get_nodes().len()
    );
    println!(
        "Compiled stylesheet cache: {} bytes",
        compiled as i128 - baseline as i128
    );
    println!(
        "Additional inline cache:    {} bytes",
        warmed as i128 - compiled as i128
    );
    println!(
        "After cache drop vs baseline: {:+} bytes",
        released as i128 - baseline as i128
    );
    Ok(())
}
