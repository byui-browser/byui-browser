//! Coverage for the native form-control frame: the rounded grey ring that
//! unstyled controls get, and the author styling that turns it off.

use layout::{FontMetrics, Size, VerticalMetrics, layout_document};
use paint::{Color, DisplayItem, DisplayList, paint_document};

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

fn paint(body: &str, css: &str) -> DisplayList {
    let document = html::parse_raw_html(format!("<html><body>{body}</body></html>"));
    let styles = css::style_document(&document, &[css::parse_stylesheet(css)]);
    let tree = layout_document(
        &document,
        &styles,
        Size {
            width: 300.0,
            height: 200.0,
        },
        &TestFont,
    );
    paint_document(&tree)
}

fn color(name: &str) -> Color {
    Color::from(css::parse_color(name).unwrap())
}

const GREY: &str = "#767676";
const RESET: &str = "body { margin: 0 }";

fn rounded(list: &DisplayList, fill: Color) -> Vec<&DisplayItem> {
    list.items
        .iter()
        .filter(|item| matches!(item, DisplayItem::FillRoundedRect { color, .. } if *color == fill))
        .collect()
}

fn rects(list: &DisplayList, fill: Color) -> Vec<&DisplayItem> {
    list.items
        .iter()
        .filter(|item| matches!(item, DisplayItem::FillRect { color, .. } if *color == fill))
        .collect()
}

#[test]
fn unstyled_text_field_draws_a_two_pixel_rounded_grey_ring() {
    let list = paint("<input>", RESET);
    let rings = rounded(&list, color(GREY));
    assert_eq!(rings.len(), 1, "{:#?}", list.items);
    let DisplayItem::FillRoundedRect { rect, radii, .. } = rings[0] else {
        unreachable!()
    };
    assert_eq!((rect.x, rect.y), (0.0, 0.0));
    for corner in radii.into_array() {
        assert_eq!((corner.horizontal, corner.vertical), (2.0, 2.0));
    }
    // The interior is filled with the (white) background inside the ring.
    assert!(list.items.iter().any(
        |item| matches!(item, DisplayItem::FillRoundedRect { rect: inner, color, .. }
                if *color == color_white() && inner.x == 1.0 && inner.y == 1.0)
    ));
    // No square grey border strips are drawn.
    assert!(rects(&list, color(GREY)).is_empty());
}

fn color_white() -> Color {
    color("white")
}

#[test]
fn every_native_control_kind_gets_the_frame() {
    for markup in [
        "<input>",
        "<input type=text value=x>",
        "<input type=password>",
        "<textarea></textarea>",
        "<select><option>a</option></select>",
        "<button>Go</button>",
    ] {
        let list = paint(markup, RESET);
        assert!(
            !rounded(&list, color(GREY)).is_empty(),
            "{markup}: {:#?}",
            list.items
        );
    }
}

#[test]
fn non_controls_never_get_the_frame() {
    for markup in [
        "<div style='border: 1px solid #767676'>x</div>",
        "<p>x</p>",
        "<span>x</span>",
    ] {
        let list = paint(markup, RESET);
        assert!(rounded(&list, color(GREY)).is_empty(), "{markup}");
    }
}

#[test]
fn author_border_replaces_the_native_frame() {
    let list = paint(
        "<input>",
        "body { margin: 0 } input { border: 3px solid red }",
    );
    let red = color("red");
    assert!(rects(&list, red).iter().any(|item| matches!(
        item,
        DisplayItem::FillRect { rect, .. } if rect.height == 3.0
    )));
    assert!(rounded(&list, color(GREY)).is_empty());
}

#[test]
fn author_border_color_alone_counts_as_author_styled() {
    let list = paint("<input>", "body { margin: 0 } input { border-color: red }");
    assert!(rounded(&list, color(GREY)).is_empty());
}

#[test]
fn author_background_turns_off_the_native_frame() {
    for css in [
        "input { background: #eee }",
        "input { background-color: #eee }",
        "input { background-image: linear-gradient(red, blue) }",
    ] {
        let list = paint("<input>", &format!("{RESET} {css}"));
        assert!(rounded(&list, color(GREY)).is_empty(), "{css}");
    }
}

#[test]
fn author_background_is_painted_instead() {
    let list = paint(
        "<input>",
        "body { margin: 0 } input { background-color: #ff0000 }",
    );
    let painted = list.items.iter().any(|item| {
        matches!(
            item,
            DisplayItem::FillRect { color, .. } | DisplayItem::FillRoundedRect { color, .. }
                if *color == color_red()
        )
    });
    assert!(painted, "{:#?}", list.items);
}

fn color_red() -> Color {
    Color {
        r: 255,
        g: 0,
        b: 0,
        a: 255,
    }
}

#[test]
fn inline_style_background_turns_off_the_native_frame() {
    let list = paint("<input style='background: #eee'>", RESET);
    assert!(rounded(&list, color(GREY)).is_empty());
}

#[test]
fn author_border_radius_alone_keeps_the_native_look_and_the_authors_radius() {
    let list = paint("<input>", "body { margin: 0 } input { border-radius: 8px }");
    let rings = rounded(&list, color(GREY));
    assert_eq!(rings.len(), 1, "{:#?}", list.items);
    let DisplayItem::FillRoundedRect { radii, .. } = rings[0] else {
        unreachable!()
    };
    for corner in radii.into_array() {
        assert_eq!((corner.horizontal, corner.vertical), (8.0, 8.0));
    }
}

#[test]
fn appearance_none_turns_off_the_native_frame() {
    for property in ["appearance: none", "-webkit-appearance: none"] {
        let list = paint("<input>", &format!("{RESET} input {{ {property} }}"));
        assert!(
            rounded(&list, color(GREY)).is_empty(),
            "{property}: {:#?}",
            list.items
        );
    }
}

#[test]
fn appearance_auto_keeps_the_native_frame() {
    let list = paint("<input>", "body { margin: 0 } input { appearance: auto }");
    assert_eq!(rounded(&list, color(GREY)).len(), 1);
}

#[test]
fn a_parents_author_styling_does_not_unstyle_its_control() {
    let list = paint(
        "<div class=box><input></div>",
        "body { margin: 0 } .box { border: 2px solid red; background: #eee }",
    );
    assert_eq!(rounded(&list, color(GREY)).len(), 1);
}

#[test]
fn other_author_properties_do_not_turn_off_the_frame() {
    let list = paint(
        "<input>",
        "body { margin: 0 } input { width: 100px; padding: 4px; color: red; margin: 3px; font-size: 20px }",
    );
    assert_eq!(rounded(&list, color(GREY)).len(), 1);
}

#[test]
fn thick_user_agent_borders_are_limited_to_one_pixel_in_the_frame() {
    // A bare control frame never paints a ring thicker than one pixel: the
    // inner fill sits one pixel inside the outer ring.
    let list = paint("<input>", RESET);
    let DisplayItem::FillRoundedRect { rect: outer, .. } = rounded(&list, color(GREY))[0] else {
        unreachable!()
    };
    let inner = list.items.iter().find_map(|item| match item {
        DisplayItem::FillRoundedRect { rect, color, .. } if *color == color_white() => Some(*rect),
        _ => None,
    });
    let inner = inner.expect("inner fill");
    assert!((inner.x - outer.x - 1.0).abs() < 0.01);
    assert!((outer.width - inner.width - 2.0).abs() < 0.01);
    assert!((outer.height - inner.height - 2.0).abs() < 0.01);
}

#[test]
fn disabled_and_readonly_controls_still_draw_a_frame() {
    for markup in [
        "<input disabled>",
        "<input readonly>",
        "<textarea disabled></textarea>",
    ] {
        let list = paint(markup, RESET);
        assert!(!rounded(&list, color(GREY)).is_empty(), "{markup}");
    }
}
