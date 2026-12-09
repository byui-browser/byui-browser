//! The style, layout, restyle loop behind `@container` rules.

use layout::{FontMetrics, Size, VerticalMetrics, container_sizes, layout_document};

struct TestFont;

impl FontMetrics for TestFont {
    fn advance(&self, _character: char, font_size: f32) -> f32 {
        font_size / 2.0
    }

    fn vertical_metrics(&self, font_size: f32) -> VerticalMetrics {
        VerticalMetrics {
            ascent: font_size * 0.8,
            descent: font_size * 0.2,
            line_gap: font_size * 0.2,
        }
    }
}

/// Lays out `html` twice, the second time with container queries resolved,
/// and returns the height of `#t`.
fn target_height(css_text: &str) -> f32 {
    let document = html::parse_raw_html("<div id='c'><div id='t'></div></div>");
    let prepared = css::PreparedStyles::new(
        &[css::parse_stylesheet(css_text)],
        css::StyleContext::default(),
    );
    let viewport = Size {
        width: 800.0,
        height: 600.0,
    };
    let state = css::SelectorState::default();
    let time = std::time::Duration::ZERO;
    let mut styles = prepared.style(&document, state, time);
    let mut tree = layout_document(&document, &styles, viewport, &TestFont);
    if prepared.has_container_queries() {
        let sizes = container_sizes(&styles, &tree);
        styles = prepared.style_with_containers(&document, state, time, &sizes);
        tree = layout_document(&document, &styles, viewport, &TestFont);
    }
    let node = document.get_element_by_id("t").unwrap();
    fn find(b: &layout::LayoutBox, node: html::NodeID) -> Option<f32> {
        if b.node == Some(node) {
            return Some(b.rect.height);
        }
        b.children.iter().find_map(|child| find(child, node))
    }
    find(&tree.root, node).expect("#t has a box")
}

const BASE: &str = "#c { container: card / inline-size; width: 300px; padding: 10px } \
                    #t { height: 20px }";

#[test]
fn container_query_matches_content_box_width() {
    // The container is 300px wide in its content box.
    let css = format!("{BASE} @container (min-width: 300px) {{ #t {{ height: 40px }} }}");
    assert_eq!(target_height(&css), 40.0);
    let css = format!("{BASE} @container card (min-width: 301px) {{ #t {{ height: 40px }} }}");
    assert_eq!(target_height(&css), 20.0);
    let css = format!("{BASE} @container (width < 400px) {{ #t {{ height: 55px }} }}");
    assert_eq!(target_height(&css), 55.0);
}

#[test]
fn container_query_without_a_container_never_matches() {
    let css = "#t { height: 20px } @container (min-width: 1px) { #t { height: 40px } }";
    assert_eq!(target_height(css), 20.0);
}
