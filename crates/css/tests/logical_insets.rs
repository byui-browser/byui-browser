//! Logical inset properties (CSS Logical Properties 1 §3.2) map to physical
//! `top`, `right`, `bottom`, and `left` by direction and writing mode.

use css::{parse_stylesheet, style_document};
use html::parse_raw_html;

fn style(html: &str, sheet: &str, property: &str) -> Option<String> {
    let document = parse_raw_html(html.into());
    let styles = style_document(&document, &[parse_stylesheet(sheet)]);
    let node = document.get_element_by_id("t")?;
    styles.value_for(node, property).map(str::to_owned)
}

fn all_sides(html: &str, sheet: &str) -> [Option<String>; 4] {
    ["top", "right", "bottom", "left"].map(|side| style(html, sheet, side))
}

fn some(value: &str) -> Option<String> {
    Some(value.to_owned())
}

#[test]
fn inline_insets_map_to_left_and_right_in_ltr() {
    let sides = all_sides(
        "<div id=t></div>",
        "div { position: absolute; inset-inline-start: 1px; inset-inline-end: 2px }",
    );
    assert_eq!(sides, [None, some("2px"), None, some("1px")]);
}

#[test]
fn inline_insets_swap_in_rtl() {
    let sides = all_sides(
        "<div id=t></div>",
        "div { direction: rtl; position: absolute; inset-inline-start: 0 }",
    );
    assert_eq!(sides, [None, some("0"), None, None]);
}

#[test]
fn block_insets_map_to_top_and_bottom() {
    let sides = all_sides(
        "<div id=t></div>",
        "div { inset-block-start: 3px; inset-block-end: 4px }",
    );
    assert_eq!(sides, [some("3px"), None, some("4px"), None]);
}

#[test]
fn vertical_writing_modes_rotate_the_axes() {
    let sheet = |mode: &str| {
        format!(
            "div {{ writing-mode: {mode}; inset-block-start: 1px; inset-block-end: 2px; \
             inset-inline-start: 3px; inset-inline-end: 4px }}"
        )
    };
    assert_eq!(
        all_sides("<div id=t></div>", &sheet("vertical-rl")),
        [some("3px"), some("1px"), some("4px"), some("2px")]
    );
    assert_eq!(
        all_sides("<div id=t></div>", &sheet("vertical-lr")),
        [some("3px"), some("2px"), some("4px"), some("1px")]
    );
}

#[test]
fn inset_shorthands_set_both_edges() {
    let sheet = "div { inset-inline: 5px 6px; inset-block: 7px }";
    assert_eq!(
        all_sides("<div id=t></div>", sheet),
        [some("7px"), some("6px"), some("7px"), some("5px")]
    );
    assert_eq!(
        all_sides("<div id=t style='direction: rtl'></div>", sheet),
        [some("7px"), some("5px"), some("7px"), some("6px")]
    );
}

#[test]
fn a_later_physical_inset_overrides_an_earlier_logical_one() {
    let sheet = "div { inset-inline-start: 1px } #t { left: 9px }";
    assert_eq!(style("<div id=t></div>", sheet, "left"), some("9px"));
}
