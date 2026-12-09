//! Invalid declarations are dropped before the cascade, so fallbacks work.

use css::{ComputedStyles, parse_stylesheet, style_document};
use html::parse_raw_html;

/// Styles `html` with `css` and returns the computed `property` of `#t`.
fn computed(html: &str, css: &str, property: &str) -> Option<String> {
    let document = parse_raw_html(html);
    let styles: ComputedStyles = style_document(&document, &[parse_stylesheet(css)]);
    let node = document.get_element_by_id("t")?;
    styles.value_for(node, property).map(str::to_owned)
}

fn sheet(css: &str, property: &str) -> Option<String> {
    computed("<div id='t'></div>", css, property)
}

#[test]
fn invalid_display_falls_back_to_the_earlier_declaration() {
    assert_eq!(
        sheet("div { display: flex; display: bogus }", "display").as_deref(),
        Some("flex")
    );
}

#[test]
fn unsupported_height_keyword_keeps_the_earlier_length() {
    assert_eq!(
        sheet("div { height: 10px; height: fit-content }", "height").as_deref(),
        Some("10px")
    );
    // Width supports the intrinsic keywords.
    assert_eq!(
        sheet("div { width: 10px; width: fit-content }", "width").as_deref(),
        Some("fit-content")
    );
}

#[test]
fn ie_hack_and_quoted_keywords_are_dropped() {
    assert_eq!(
        sheet("div { display: block; display: none \\9 }", "display").as_deref(),
        Some("block")
    );
    assert_eq!(
        sheet("div { display: block; display: 'none' }", "display").as_deref(),
        Some("block")
    );
}

#[test]
fn invalid_declaration_does_not_beat_a_lower_priority_rule() {
    assert_eq!(
        sheet(
            "div { position: absolute } #t { position: sticky-ish }",
            "position"
        )
        .as_deref(),
        Some("absolute")
    );
}

#[test]
fn var_values_and_css_wide_keywords_are_kept() {
    // The `var()` declarations survive parsing and win once substituted.
    assert_eq!(
        sheet(
            "div { --d: flex; display: block; display: var(--d) }",
            "display"
        )
        .as_deref(),
        Some("flex")
    );
    assert_eq!(
        sheet(
            "div { --m: 7px; margin: 1px; margin: var(--m) }",
            "margin-top"
        )
        .as_deref(),
        Some("7px")
    );
    // A CSS-wide keyword is valid, so it replaces the earlier declaration.
    assert_ne!(
        sheet("div { float: left; float: initial }", "float").as_deref(),
        Some("left")
    );
}

#[test]
fn inline_style_attribute_falls_back() {
    assert_eq!(
        computed(
            "<div id='t' style='display:flex;display:-bogus'></div>",
            "",
            "display"
        )
        .as_deref(),
        Some("flex")
    );
}

#[test]
fn webkit_box_maps_to_flex_and_box_orient_to_flex_direction() {
    let css = "div { display: -webkit-box; -webkit-box-orient: vertical }";
    assert_eq!(sheet(css, "display").as_deref(), Some("flex"));
    assert_eq!(sheet(css, "flex-direction").as_deref(), Some("column"));
    assert_eq!(
        sheet("div { display: -webkit-inline-box }", "display").as_deref(),
        Some("inline-flex")
    );
    assert_eq!(
        sheet("div { display: -webkit-flex }", "display").as_deref(),
        Some("flex")
    );
    assert_eq!(
        sheet("div { display: -webkit-inline-flex }", "display").as_deref(),
        Some("inline-flex")
    );
    assert_eq!(
        sheet("div { -webkit-box-orient: horizontal }", "flex-direction").as_deref(),
        Some("row")
    );
    assert_eq!(
        sheet("div { -webkit-align-items: center }", "align-items").as_deref(),
        Some("center")
    );
    assert_eq!(
        sheet("div { -webkit-box-align: start }", "align-items").as_deref(),
        Some("flex-start")
    );
}

#[test]
fn lengths_and_colors_are_validated() {
    assert_eq!(
        sheet("div { width: 5px; width: -3px }", "width").as_deref(),
        Some("5px")
    );
    assert_eq!(
        sheet(
            "div { margin-left: -3px; margin-left: bogus }",
            "margin-left"
        )
        .as_deref(),
        Some("-3px")
    );
    assert_eq!(
        sheet("div { width: calc(100% - 10px) }", "width").as_deref(),
        Some("calc(100% - 10px)")
    );
    assert_eq!(
        sheet("div { color: red; color: 12px }", "color").as_deref(),
        Some("red")
    );
    for color in [
        "transparent",
        "currentcolor",
        "#fff",
        "rgb(1, 2, 3)",
        "hsl(0 0% 0%)",
    ] {
        assert_eq!(
            sheet(&format!("div {{ color: {color} }}"), "color").as_deref(),
            Some(color)
        );
    }
}

#[test]
fn shorthands_validate_their_longhands() {
    assert_eq!(
        sheet("div { padding-top: 4px; padding: -1px }", "padding-top").as_deref(),
        Some("4px")
    );
    assert_eq!(
        sheet(
            "div { border-top-style: solid; border-top-style: wavy }",
            "border-top-style"
        )
        .as_deref(),
        Some("solid")
    );
}

#[test]
fn invalid_backgrounds_keep_the_earlier_declaration() {
    let css = "div { background: red; background: url(x) bogus }";
    assert_eq!(sheet(css, "background-color").as_deref(), Some("red"));
    assert_eq!(sheet(css, "background-image").as_deref(), Some("none"));
    for (property, good, bad) in [
        (
            "background-image",
            "linear-gradient(red, blue)",
            "cross-fade(url(a.png), url(b.png), 50%)",
        ),
        ("background-position", "right 5px top", "top 5px"),
        ("background-size", "calc(50% - 2px)", "-1px"),
        ("background-repeat", "space", "repeat-x repeat"),
    ] {
        let css = format!("div {{ {property}: {good}; {property}: {bad} }}");
        assert_eq!(sheet(&css, property).as_deref(), Some(good), "{bad}");
    }
    // An image layout cannot draw drops only that longhand of the shorthand.
    let css = "div { background: blue; background: cross-fade(url(a.png), url(b.png), 50%) lime }";
    assert_eq!(sheet(css, "background-color").as_deref(), Some("lime"));
}

#[test]
fn misc_keyword_properties_drop_invalid_values() {
    for (property, good, bad) in [
        ("float", "left", "middle"),
        ("clear", "both", "all"),
        ("visibility", "hidden", "none"),
        ("box-sizing", "border-box", "padding-box"),
        ("overflow-x", "hidden", "bogus"),
        ("text-align", "-webkit-center", "middle"),
        ("white-space", "nowrap", "wrap"),
        ("vertical-align", "middle", "center"),
        ("font-weight", "bold", "heavy"),
        ("font-style", "italic", "slanted"),
        ("opacity", "0.5", "half"),
        ("z-index", "3", "3.5"),
        ("flex-direction", "column", "vertical"),
        ("justify-content", "space-between", "justified"),
        ("align-items", "center", "middle"),
    ] {
        assert_eq!(
            sheet(
                &format!("div {{ {property}: {good}; {property}: {bad} }}"),
                property
            )
            .as_deref(),
            Some(good),
            "{property}: {bad}"
        );
    }
}
