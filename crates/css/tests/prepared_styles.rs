//! Prepared CSS must stay equivalent to fresh styling as page inputs change.

use css::{PreparedStyles, SelectorState, StyleContext, parse_stylesheet};
use std::time::Duration;

#[test]
fn prepared_styles_follow_dom_state_and_animation_time() {
    let sheets = [parse_stylesheet(
        "@keyframes fade { from { opacity: 0 } to { opacity: 1 } }
         div { color: red; animation: fade 2s linear forwards }
         div:hover { color: blue }
         div::before { content: 'hello'; color: inherit }
         .changed { padding: 12px }
         @media (max-width: 600px) { div { margin: 7px } }",
    )];
    let context = StyleContext {
        viewport_width: 500.0,
        ..StyleContext::default()
    };
    let prepared = PreparedStyles::new(&sheets, context);
    for source in [
        "<div>hello</div>",
        "<div class=changed style='font-size:24px'>changed<span>child</span></div>",
    ] {
        let dom = html::parse_raw_html(source);
        let element = dom.get_nodes().iter().position(|node| matches!(node.get_kind(), html::NodeKind::Element(el) if el.get_name() == "div")).unwrap();
        for state in [
            SelectorState::default(),
            SelectorState {
                hovered: Some(html::NodeID::new(element)),
                ..SelectorState::default()
            },
        ] {
            for time in [
                Duration::ZERO,
                Duration::from_secs(1),
                Duration::from_secs(3),
            ] {
                assert_eq!(
                    prepared.style(&dom, state, time),
                    css::style_document_with_state_context_at(&dom, &sheets, state, time, context)
                );
            }
        }
    }
}

#[test]
fn rebuilding_prepared_styles_applies_new_sheets_and_media() {
    let dom = html::parse_raw_html("<div>hello</div>");
    for source in [
        "div { color: red }",
        "div { color: blue } @media (max-width: 600px) { div { display: none } }",
    ] {
        let sheets = [parse_stylesheet(source)];
        for width in [500.0, 1000.0] {
            let context = StyleContext {
                viewport_width: width,
                ..StyleContext::default()
            };
            assert_eq!(
                PreparedStyles::new(&sheets, context).style(
                    &dom,
                    SelectorState::default(),
                    Duration::ZERO
                ),
                css::style_document_with_context(&dom, &sheets, context)
            );
        }
    }
}
