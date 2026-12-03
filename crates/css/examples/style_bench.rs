//! Measures CSS parsing, compilation, selector matching, and full style passes.
//!
//! Run with `cargo run -p css --release --example style_bench`.
//!
//! The benchmark uses a generated issue tracker and a large synthetic
//! utility-class workload. It reports medians of nine runs after one warm-up.
//! Full style passes include matching. The isolated matching pass measures
//! candidate lookup and selector checks with the same rule index and matchers.

use std::fmt::Write as _;
use std::hint::black_box;
use std::time::{Duration, Instant};

const RULES: usize = 12_000;
const ELEMENTS: usize = 4_000;
const SAMPLES: usize = 9;

fn utility_stylesheet() -> String {
    let mut css = String::new();
    for index in 0..RULES {
        let class = format!("c{}", index % 3_000);
        let selector = match index % 10 {
            0 => format!(".{class}"),
            1 => format!(".{class}:hover"),
            2 => format!(".wrap .{class}"),
            3 => format!(".row > .{class}"),
            4 => format!("[data-mode=dark] .{class}"),
            5 => format!("div.{class}, span.{class}"),
            6 => format!(".{class}::before"),
            7 => format!(".{class}:not(.disabled)"),
            8 => format!("#id{index}"),
            _ => format!("a[href^=\"/{class}\"]"),
        };
        writeln!(
            css,
            "/* rule {index} */ {selector} {{ margin: {}px; color: #{:06x}; padding: 1px 2px }}",
            index % 7,
            index * 97 % 0xff_ffff
        )
        .unwrap();
    }
    css
}

fn utility_document() -> String {
    let mut html = String::from("<html data-mode=dark><body><div class='wrap'>");
    let mut open = 0;
    for index in 0..ELEMENTS {
        let classes = format!("c{} c{} row", index * 7 % 3_000, index * 13 % 3_000);
        match index % 4 {
            0 => {
                write!(html, "<div class='{classes}' id='id{index}'>").unwrap();
                open += 1;
            }
            1 => write!(html, "<span class='{classes}'>text</span>").unwrap(),
            2 => write!(
                html,
                "<a href='/c{}' class='{classes}'>link</a>",
                index % 3_000
            )
            .unwrap(),
            _ => {
                if open > 0 {
                    html.push_str("</div>");
                    open -= 1;
                }
            }
        }
    }
    html.push_str("</div></body></html>");
    html
}

fn issue_tracker_document() -> String {
    let mut html = String::from(
        "<!doctype html><html lang='en'><head><title>Issues</title></head><body>
         <header class='site-header'><a href='/'>Projects</a>
         <nav aria-label='Project'><a href='/issues' aria-current='page'>Issues</a>
         <a href='/pulls'>Pull requests</a></nav></header>
         <main class='project'><h1>Browser engine</h1>
         <aside class='sidebar'><h2>Filters</h2><form>
         <label for='query'>Search issues</label><input id='query' type='search'>
         <label><input type='checkbox' checked>Open only</label>
         <button type='submit'>Apply</button></form></aside>
         <section class='results' aria-label='Issues'><ul class='issue-list'>",
    );
    let subjects = [
        "Respect locale in date formatting",
        "Keep focus when replacing a tab",
        "Fix horizontal overflow on narrow windows",
        "Improve animation timing tests",
    ];
    for id in 1..=120 {
        let (status, label) = match id % 4 {
            0 => ("closed", "fixed"),
            1 => ("open", "bug"),
            2 => ("open", "enhancement"),
            _ => ("open", "needs-review"),
        };
        let title_id = if id == 2 { " id='hover-target'" } else { "" };
        writeln!(
            html,
            "<li class='issue' data-status='{status}'>
             <article><h2><a{title_id} class='issue-title' href='/issues/{id}'>{subject}</a></h2>
             <p class='issue-meta'><span class='issue-number'>#{id}</span>
             opened by <a href='/people/contributor'>contributor</a>
             <time datetime='2026-10-19'>Oct 19</time></p>
             <ul class='labels'><li><a class='label' data-label='{label}' href='/labels/{label}'>{label}</a></li></ul>
             <a class='comments' href='/issues/{id}#comments' aria-label='Read comments'>{comments}</a>
             <progress class='triage' value='{progress}' max='100' style='width: 5rem'></progress>
             </article></li>",
            subject = subjects[id % subjects.len()],
            comments = id % 12,
            progress = id % 100,
        )
        .unwrap();
    }
    html.push_str(
        "</ul><nav class='pagination' aria-label='Pagination'><a href='?page=2'>Next</a>
         </nav></section></main><footer>Browser engine issue tracker</footer></body></html>",
    );
    html
}

fn timed<T>(mut run: impl FnMut() -> T) -> Duration {
    let mut samples = [Duration::ZERO; SAMPLES];
    for sample in &mut samples {
        let start = Instant::now();
        let result = black_box(run());
        *sample = start.elapsed();
        drop(result);
    }
    median(&mut samples)
}

fn median(samples: &mut [Duration; SAMPLES]) -> Duration {
    samples.sort_unstable();
    samples[SAMPLES / 2]
}

fn benchmark(name: &str, css: &str, html: String) {
    let dom = html::parse_raw_html(html);
    let state = css::SelectorState {
        hovered: dom.get_element_by_id("hover-target"),
        ..Default::default()
    };
    let sheet = css::parse_stylesheet(css);
    let sheets = std::slice::from_ref(&sheet);
    let cache = css::prepare_style_cache(sheets);
    let time = Duration::ZERO;

    let counts = css::measure_selector_matching(&dom, &cache, state);
    black_box(css::style_document_with_state_at(&dom, sheets, state, time));
    black_box(css::style_document_with_cache(
        &dom, sheets, &cache, state, time,
    ));
    let parse = timed(|| css::parse_stylesheet(black_box(css)));
    let compile = timed(|| css::prepare_style_cache(black_box(sheets)));
    let uncached = timed(|| css::style_document_with_state_at(&dom, sheets, state, time));
    let cached = timed(|| css::style_document_with_cache(&dom, sheets, &cache, state, time));

    let mut setup = [Duration::ZERO; SAMPLES];
    let mut matching = [Duration::ZERO; SAMPLES];
    for (setup, matching) in setup.iter_mut().zip(&mut matching) {
        let stats = css::measure_selector_matching(&dom, &cache, state);
        *setup = stats.setup_time;
        *matching = stats.matching_time;
    }

    println!("\n{name} ({SAMPLES} samples, median wall-clock time)");
    println!(
        "  CSS: {} bytes, {} top-level rules; DOM: {} elements",
        css.len(),
        sheet.rules.len(),
        counts.elements,
    );
    println!("  Parse stylesheet: {parse:?}");
    println!("  Compile author stylesheet: {compile:?}");
    println!(
        "  Build rule index and element tree: {:?}",
        median(&mut setup)
    );
    println!(
        "  Isolated selector matching: {:?} ({} checked, {} matched, {} indexed)",
        median(&mut matching),
        counts.candidates_checked,
        counts.matches,
        counts.indexed_selectors,
    );
    println!("  Full style pass, uncached author CSS: {uncached:?}");
    println!("  Full style pass, cached author CSS:   {cached:?}");
}

fn main() {
    benchmark(
        "Generated issue tracker",
        include_str!("style_bench/issue_tracker.css"),
        issue_tracker_document(),
    );
    benchmark(
        "Synthetic utility classes",
        &utility_stylesheet(),
        utility_document(),
    );
}
