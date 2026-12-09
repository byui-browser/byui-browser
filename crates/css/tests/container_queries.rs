//! `@container` rules applied through `PreparedStyles::style_with_containers`.

use css::{
    ContainerBox, ContainerKind, ContainerSizes, PreparedStyles, SelectorState, StyleContext,
    parse_stylesheet,
};
use html::parse_raw_html;
use std::time::Duration;

const SHEET: &str = "#box { container: card / inline-size; height: 10px }
    #t { height: 20px }
    @container (min-width: 400px) { #t { height: 40px } }
    @container other (min-width: 1px) { #u { height: 60px } }
    @media (min-width: 1px) { @container card (width >= 300px) { #u { width: 7px } } }";

fn height(styles: &css::ComputedStyles, document: &html::HTMLDocument, id: &str) -> String {
    let node = document.get_element_by_id(id).unwrap();
    styles.value_for(node, "height").unwrap_or("").to_owned()
}

fn render(width: f32) -> (css::ComputedStyles, html::HTMLDocument) {
    let document = parse_raw_html("<div id='box'><p id='t'>x</p><p id='u'>y</p></div>");
    let prepared = PreparedStyles::new(&[parse_stylesheet(SHEET)], StyleContext::default());
    assert!(prepared.has_container_queries());
    let mut sizes = ContainerSizes::default();
    sizes.insert(
        document.get_element_by_id("box").unwrap(),
        ContainerBox {
            kind: ContainerKind::InlineSize,
            names: vec!["card".into()],
            width,
            height: 0.0,
        },
    );
    let styles =
        prepared.style_with_containers(&document, SelectorState::default(), Duration::ZERO, &sizes);
    (styles, document)
}

#[test]
fn container_rules_apply_when_the_nearest_container_matches() {
    let (styles, document) = render(500.0);
    assert_eq!(height(&styles, &document, "t"), "40px");
    // The named query for a different container never matches.
    assert_ne!(height(&styles, &document, "u"), "60px");
    let u = document.get_element_by_id("u").unwrap();
    assert_eq!(styles.value_for(u, "width"), Some("7px"));
}

#[test]
fn container_rules_do_not_apply_when_the_query_fails() {
    let (styles, document) = render(350.0);
    assert_eq!(height(&styles, &document, "t"), "20px");
    let u = document.get_element_by_id("u").unwrap();
    assert_eq!(styles.value_for(u, "width"), Some("7px"));
    let (styles, document) = render(100.0);
    let u = document.get_element_by_id("u").unwrap();
    assert_eq!(styles.value_for(u, "width"), None);
}

#[test]
fn plain_style_ignores_container_rules() {
    let document = parse_raw_html("<div id='box'><p id='t'>x</p></div>");
    let prepared = PreparedStyles::new(&[parse_stylesheet(SHEET)], StyleContext::default());
    let styles = prepared.style(&document, SelectorState::default(), Duration::ZERO);
    assert_eq!(height(&styles, &document, "t"), "20px");
    let box_node = document.get_element_by_id("box").unwrap();
    assert_eq!(
        styles.value_for(box_node, "container-type"),
        Some("inline-size")
    );
    assert_eq!(styles.value_for(box_node, "container-name"), Some("card"));
}
