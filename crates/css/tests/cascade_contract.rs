//! Public integration tests for CSS cascade and computed styles.

use css::{
    ComputedStyles, Declaration, PseudoElement, StyleContext, parse_stylesheet, style_document,
    style_document_with_context,
};
use html::parse_raw_html;

fn value(
    styles: &ComputedStyles,
    document: &html::HTMLDocument,
    id: &str,
    property: &str,
) -> Option<String> {
    let node = document.get_element_by_id(id)?;
    styles.value_for(node, property).map(str::to_owned)
}

#[test]
fn applies_matching_stylesheet_rules() {
    let document = parse_raw_html("<p id='target'>Hello</p>");
    let sheet = parse_stylesheet("p { color: red; margin: 5px; }");
    let styles = style_document(&document, &[sheet]);

    assert_eq!(
        value(&styles, &document, "target", "color").as_deref(),
        Some("red")
    );
    assert_eq!(
        value(&styles, &document, "target", "margin-top").as_deref(),
        Some("5px")
    );
}

#[test]
fn inline_styles_override_normal_author_styles() {
    let document = parse_raw_html("<p id='target' style='color: blue'>Hello</p>");
    let sheet = parse_stylesheet("p { color: red; }");
    let styles = style_document(&document, &[sheet]);

    assert_eq!(
        value(&styles, &document, "target", "color").as_deref(),
        Some("blue")
    );
}

#[test]
fn important_declarations_override_normal_declarations() {
    let document = parse_raw_html("<p id='target' class='item'>Hello</p>");
    let sheet = parse_stylesheet(
        "p { color: green !important; } .item { color: red; } #target { color: blue; }",
    );
    let styles = style_document(&document, &[sheet]);

    assert_eq!(
        value(&styles, &document, "target", "color").as_deref(),
        Some("green")
    );
}

#[test]
fn specificity_and_source_order_determine_the_winner() {
    let document = parse_raw_html("<p id='target' class='item'>Hello</p>");
    let sheet =
        parse_stylesheet("p { color: green; } .item { color: red; } #target { color: blue; }");
    let styles = style_document(&document, &[sheet]);

    assert_eq!(
        value(&styles, &document, "target", "color").as_deref(),
        Some("blue")
    );

    let later = parse_stylesheet("p { color: red; color: blue; }");
    let styles = style_document(&document, &[later]);
    assert_eq!(
        value(&styles, &document, "target", "color").as_deref(),
        Some("blue")
    );
}

#[test]
fn later_stylesheets_override_earlier_stylesheets() {
    let document = parse_raw_html("<p id='target'>Hello</p>");
    let first = parse_stylesheet("p { color: red; }");
    let second = parse_stylesheet("p { color: blue; }");
    let styles = style_document(&document, &[first, second]);

    assert_eq!(
        value(&styles, &document, "target", "color").as_deref(),
        Some("blue")
    );
}

#[test]
fn inherited_properties_reach_descendants() {
    let document = parse_raw_html(
        "<div id='parent' style='color: red; font-size: 20px'><p id='child'>Hello</p></div>",
    );
    let styles = style_document(&document, &[]);

    assert_eq!(
        value(&styles, &document, "child", "color").as_deref(),
        Some("red")
    );
    assert_eq!(
        value(&styles, &document, "child", "font-size").as_deref(),
        Some("20px")
    );
}

#[test]
fn letter_spacing_resolves_lengths_and_inherits_its_computed_value() {
    let document = parse_raw_html(
        "<div id='parent' style='font-size: 20px; letter-spacing: .1em'><p id='child' style='font-size: 10px'>Hello</p><p id='override' style='font-size: 10px; letter-spacing: .3em'>World</p></div>",
    );
    let styles = style_document(&document, &[]);

    assert_eq!(
        value(&styles, &document, "parent", "letter-spacing").as_deref(),
        Some("2px")
    );
    assert_eq!(
        value(&styles, &document, "child", "letter-spacing").as_deref(),
        Some("2px")
    );
    assert_eq!(
        value(&styles, &document, "override", "letter-spacing").as_deref(),
        Some("3px")
    );
}

#[test]
fn normal_letter_spacing_computes_to_zero() {
    let document = parse_raw_html("<p id='target' style='letter-spacing: normal'>Hello</p>");
    let styles = style_document(&document, &[]);

    assert_eq!(
        value(&styles, &document, "target", "letter-spacing").as_deref(),
        Some("0px")
    );
}

#[test]
fn unicode_values_do_not_interrupt_style_computation() {
    let document = parse_raw_html(
        "<div style='font-size: 20px'><p id='target'>Hello</p></div><p id='other'>World</p>",
    );
    let sheet = parse_stylesheet(
        "#target { font-family: 日本語; font-size: ééé; color: green; } #other { font-size: 24px; }",
    );
    let styles = style_document(&document, &[sheet]);

    assert_eq!(
        value(&styles, &document, "target", "font-family").as_deref(),
        Some("日本語")
    );
    assert_eq!(
        value(&styles, &document, "target", "font-size").as_deref(),
        Some("20px")
    );
    assert_eq!(
        value(&styles, &document, "target", "color").as_deref(),
        Some("green")
    );
    assert_eq!(
        value(&styles, &document, "other", "font-size").as_deref(),
        Some("24px")
    );
}

#[test]
fn font_size_initial_resets_to_medium_instead_of_inheriting() {
    let document = parse_raw_html(
        "<div id='parent' style='font-size: 30px'><p id='child' style='font-size: initial'>Hi</p></div>",
    );
    let styles = style_document(&document, &[]);
    assert_eq!(
        value(&styles, &document, "child", "font-size").as_deref(),
        Some("16px")
    );
}

#[test]
fn resolves_css_wide_keywords() {
    let document = parse_raw_html(
        "<div id='parent' style='color: red; margin-left: 5px'><p id='child' style='color: initial; margin-left: inherit'>Hello</p></div>",
    );
    let styles = style_document(&document, &[]);

    assert_eq!(
        value(&styles, &document, "child", "color").as_deref(),
        Some("black")
    );
    assert_eq!(
        value(&styles, &document, "child", "margin-left").as_deref(),
        Some("5px")
    );
}

#[test]
fn applies_styles_to_custom_elements() {
    let document = parse_raw_html("<my-widget id='custom'></my-widget>");
    let sheet = parse_stylesheet("my-widget { color: red; }");
    let styles = style_document(&document, &[sheet]);

    assert_eq!(
        value(&styles, &document, "custom", "color").as_deref(),
        Some("red")
    );
}

#[test]
fn computed_styles_expose_declarations_and_parsed_colors() {
    let document = parse_raw_html("<p id='target'>Hello</p>");
    let sheet = parse_stylesheet("p { color: #ff0000; }");
    let styles = style_document(&document, &[sheet]);
    let node = document
        .get_element_by_id("target")
        .expect("target element");

    assert!(
        styles
            .declarations_for(node)
            .unwrap()
            .contains(&Declaration {
                property: "color".into(),
                value: "#ff0000".into(),
            })
    );
    assert_eq!(styles.color_for(node, "color"), css::parse_color("red"));
}

#[test]
fn viewport_context_applies_media_queries_and_viewport_font_sizes() {
    let document = parse_raw_html("<p id='target'>Hello</p>");
    let sheet = parse_stylesheet("@media (min-width: 600px) { p { font-size: 2vw; } }");
    let styles = style_document_with_context(
        &document,
        &[sheet],
        StyleContext {
            viewport_width: 800.0,
            viewport_height: 600.0,
            ..StyleContext::default()
        },
    );

    assert_eq!(
        value(&styles, &document, "target", "font-size").as_deref(),
        Some("16px")
    );
}

#[test]
fn before_and_after_get_their_own_inheriting_styles() {
    let document = parse_raw_html(
        "<div><h1 id='h' class='result'><span>FAIL</span></h1><p id='p'>x</p></div>",
    );
    let sheet = parse_stylesheet(
        "h1 { color: green; margin: 4px } \
         .result::before { content: \"SUCCESS\" } \
         h1:after { content: '!'; color: red; display: block }",
    );
    let styles = style_document(&document, &[sheet]);
    let h1 = document.get_element_by_id("h").expect("h1");
    let p = document.get_element_by_id("p").expect("p");
    let value = |which, property: &str| {
        styles
            .pseudo_declarations_for(h1, which)?
            .iter()
            .find(|declaration| declaration.property == property)
            .map(|declaration| declaration.value.clone())
    };
    assert_eq!(
        value(PseudoElement::Before, "content").as_deref(),
        Some("\"SUCCESS\"")
    );
    // Inherited from the h1; non-inherited margin is not.
    assert_eq!(
        value(PseudoElement::Before, "color").as_deref(),
        Some("green")
    );
    assert_eq!(value(PseudoElement::Before, "margin-top"), None);
    assert_eq!(value(PseudoElement::After, "color").as_deref(), Some("red"));
    assert_eq!(
        value(PseudoElement::After, "display").as_deref(),
        Some("block")
    );
    // The element itself is not styled by its pseudo-element rules.
    assert_eq!(styles.value_for(h1, "content"), None);
    assert_eq!(styles.value_for(h1, "display"), Some("block"));
    // Elements no rule targets have no pseudo-element styles.
    assert!(
        styles
            .pseudo_declarations_for(p, PseudoElement::Before)
            .is_none()
    );
}

#[test]
fn resolves_custom_properties_and_var_fallbacks() {
    let document = parse_raw_html("<p id='target'>Hello</p>");
    let sheet = parse_stylesheet(
        ":root { --accent: rgb(255, 0, 0); --gap: 10px; } p { color: var(--accent); width: calc(20px + var(--gap)); margin-left: var(--missing, 5px); }",
    );
    let styles = style_document(&document, &[sheet]);

    assert_eq!(
        value(&styles, &document, "target", "color").as_deref(),
        Some("rgb(255, 0, 0)")
    );
    assert_eq!(
        value(&styles, &document, "target", "width").as_deref(),
        Some("30px")
    );
    assert_eq!(
        value(&styles, &document, "target", "margin-left").as_deref(),
        Some("5px")
    );
}

#[test]
fn custom_properties_inherit_and_nested_fallbacks_resolve() {
    let document = parse_raw_html("<div id='parent'><p id='child'>Hello</p></div>");
    let sheet = parse_stylesheet(
        "#parent { --space: 8px; } #child { width: calc(var(--space) + var(--missing, 2px)); }",
    );
    let styles = style_document(&document, &[sheet]);

    assert_eq!(
        value(&styles, &document, "child", "width").as_deref(),
        Some("10px")
    );
}

#[test]
fn invalid_variable_cycles_remove_the_invalid_declaration() {
    let document = parse_raw_html("<p id='target'>Hello</p>");
    let sheet = parse_stylesheet(
        "p { --first: var(--second); --second: var(--first); width: var(--first); }",
    );
    let styles = style_document(&document, &[sheet]);

    assert_eq!(value(&styles, &document, "target", "width"), None);
}

#[test]
fn presentational_hints_beat_the_user_agent_sheet_but_lose_to_author_rules() {
    let document = parse_raw_html(
        "<table cellspacing=0 cellpadding=3><tr valign=top>\
         <td id=plain width=25% bgcolor=#eee>a</td>\
         <td id=styled class=c width=10 nowrap>b</td></tr></table>",
    );
    let sheet = parse_stylesheet("* { white-space: normal } .c { width: 40px }");
    let styles = style_document(&document, &[sheet]);
    let get = |id: &str, property: &str| value(&styles, &document, id, property);

    assert_eq!(get("plain", "width").as_deref(), Some("25%"));
    assert_eq!(get("plain", "background-color").as_deref(), Some("#eee"));
    // `cellpadding` overrides the user-agent `td { padding: 1px }`.
    assert_eq!(get("plain", "padding-left").as_deref(), Some("3px"));
    // `valign` on the row reaches the cells through `vertical-align: inherit`.
    assert_eq!(get("plain", "vertical-align").as_deref(), Some("top"));
    // Any author rule, even the universal selector, wins over a hint.
    assert_eq!(get("styled", "width").as_deref(), Some("40px"));
    assert_eq!(get("styled", "white-space").as_deref(), Some("normal"));
    // `border-spacing` is inherited, so the cells see the table's spacing.
    assert_eq!(get("plain", "border-spacing").as_deref(), Some("0px"));
}

#[test]
fn shorthands_using_var_expand_once_variables_are_known() {
    let document = parse_raw_html("<div id=outer><p id=a>x</p><p id=b>y</p><p id=c>z</p></div>");
    let sheet = parse_stylesheet(
        "#outer { --primary: #0b57d0; --box: 3px 4px }\
         #a { background: red; background: var(--missing, #0b57d0) }\
         #b { margin: var(--box); padding: 1px var(--box) }\
         #c { margin-top: 9px; margin: var(--missing); background: var(--primary) }",
    );
    let styles = style_document(&document, &[sheet]);
    let get = |id: &str, property: &str| value(&styles, &document, id, property);

    // The fallback applies, and the later `var()` declaration still wins
    // the cascade over the earlier literal one.
    assert_eq!(get("a", "background-color").as_deref(), Some("#0b57d0"));
    assert_eq!(get("b", "margin-top").as_deref(), Some("3px"));
    assert_eq!(get("b", "margin-left").as_deref(), Some("4px"));
    // `1px 3px 4px` after substitution: top, left-right, bottom.
    assert_eq!(get("b", "padding-top").as_deref(), Some("1px"));
    assert_eq!(get("b", "padding-right").as_deref(), Some("3px"));
    assert_eq!(get("b", "padding-bottom").as_deref(), Some("4px"));
    // An unresolvable reference makes every longhand invalid at
    // computed-value time, so they fall back to their initial values
    // instead of the overridden `margin-top: 9px`.
    assert_ne!(get("c", "margin-top").as_deref(), Some("9px"));
    assert_eq!(get("c", "background-color").as_deref(), Some("#0b57d0"));
}

#[test]
fn author_border_and_background_are_recorded_for_native_appearance() {
    let document = parse_raw_html(
        "<input id=plain><input id=bordered><input id=painted style='background: #eee'>\
         <input id=rounded>",
    );
    let sheet = parse_stylesheet("#bordered { border-color: red } #rounded { border-radius: 4px }");
    let styles = style_document(&document, &[sheet]);
    let styled = |id: &str| value(&styles, &document, id, css::AUTHOR_STYLED_PROPERTY);
    // User-agent borders and backgrounds do not count.
    assert_eq!(styled("plain"), None);
    assert_eq!(styled("bordered").as_deref(), Some("border"));
    assert_eq!(styled("painted").as_deref(), Some("background"));
    // Rounding alone keeps the native look.
    assert_eq!(styled("rounded"), None);
}

#[test]
fn media_queries_see_the_color_scheme_pixel_ratio_and_input_devices() {
    let document = parse_raw_html("<p id=t>x</p>");
    let sheet = parse_stylesheet(
        "p { color: black }\
         @media (prefers-color-scheme: dark) { p { color: white } }\
         @media (-webkit-min-device-pixel-ratio: 1.5), (min-resolution: 144dpi) { p { font-size: 20px } }\
         @media (hover: hover) and (pointer: fine) { p { margin-top: 3px } }\
         @media (prefers-reduced-motion: reduce) { p { margin-top: 9px } }\
         @media (orientation: portrait) { p { margin-left: 4px } }",
    );
    let light = style_document_with_context(
        &document,
        std::slice::from_ref(&sheet),
        StyleContext::default(),
    );
    let dark = style_document_with_context(
        &document,
        std::slice::from_ref(&sheet),
        StyleContext {
            prefers_dark: true,
            device_pixel_ratio: 2.0,
            viewport_width: 400.0,
            viewport_height: 800.0,
            ..StyleContext::default()
        },
    );
    let get = |styles: &ComputedStyles, property: &str| value(styles, &document, "t", property);
    assert_eq!(get(&light, "color").as_deref(), Some("black"));
    assert_eq!(get(&dark, "color").as_deref(), Some("white"));
    assert_eq!(get(&light, "font-size").as_deref(), Some("16px"));
    assert_eq!(get(&dark, "font-size").as_deref(), Some("20px"));
    assert_eq!(get(&light, "margin-top").as_deref(), Some("3px"));
    assert_eq!(get(&light, "margin-left"), None);
    assert_eq!(get(&dark, "margin-left").as_deref(), Some("4px"));
}

#[test]
fn svg_paint_properties_inherit_into_inline_svg() {
    let document = parse_raw_html("<span id=icon><svg id=svg><path id=path></path></svg></span>");
    let sheet = parse_stylesheet("#icon { color: #9aa0a6; fill: currentColor; stroke-width: 2 }");
    let styles = style_document(&document, &[sheet]);
    let get = |id: &str, property: &str| value(&styles, &document, id, property);
    assert_eq!(get("svg", "fill").as_deref(), Some("currentColor"));
    assert_eq!(get("path", "stroke-width").as_deref(), Some("2"));
    assert_eq!(get("path", "color").as_deref(), Some("#9aa0a6"));
}

/// Elements at the same depth are styled concurrently. Every one of many
/// siblings and their children must still inherit from its own parent,
/// resolve `rem` against the root, count its animation, and come back in
/// document order.
#[test]
fn wide_documents_inherit_per_parent_and_keep_document_order() {
    let groups = 300;
    let mut markup = String::from("<html><body>");
    for group in 0..groups {
        markup.push_str(&format!(
            "<section id='s{group}' style='color: rgb({}, 0, 0); font-size: {}px'>\
             <p id='p{group}' class='spin'><b id='b{group}'>x</b></p></section>",
            group % 256,
            10 + group % 7
        ));
    }
    markup.push_str("</body></html>");
    let document = html::parse_raw_html(&markup);
    let sheet = css::parse_stylesheet(
        "html { font-size: 20px } p { font-size: 2em } \
         p::before { content: 'x'; font-size: 1rem } \
         @keyframes turn { from { opacity: 0 } to { opacity: 1 } } \
         .spin { animation: turn 10s linear }",
    );
    let styles = css::style_document_at(&document, &[sheet], std::time::Duration::from_secs(5));
    assert_eq!(styles.running_animations, groups);
    for group in 0..groups {
        let node = |prefix: &str| {
            document
                .get_element_by_id(&format!("{prefix}{group}"))
                .expect("element exists")
        };
        let color = format!("rgb({}, 0, 0)", group % 256);
        let size = 2 * (10 + group % 7);
        assert_eq!(
            styles.value_for(node("b"), "color"),
            styles.value_for(node("s"), "color"),
            "group {group} inherits {color}"
        );
        assert_eq!(
            styles.value_for(node("b"), "font-size"),
            Some(format!("{size}px").as_str())
        );
        assert_eq!(styles.value_for(node("p"), "opacity"), Some("0.5"));
        assert_eq!(
            styles
                .pseudo_declarations_for(node("p"), css::PseudoElement::Before)
                .and_then(|declarations| declarations
                    .iter()
                    .find(|declaration| declaration.property == "font-size"))
                .map(|declaration| declaration.value.as_str()),
            Some("20px")
        );
    }
}

#[test]
fn color_mix_resolves_after_var_substitution_and_current_color() {
    let document = parse_raw_html("<p id='target'>Hello</p>");
    let sheet = parse_stylesheet(
        "p { --a: red; color: #000000; \
         background-color: color-mix(in srgb, var(--a) 50%, blue); \
         border-top-color: color-mix(in srgb, currentcolor, white); }",
    );
    let styles = style_document(&document, &[sheet]);
    let node = document.get_element_by_id("target").unwrap();
    assert_eq!(
        styles.color_for(node, "background-color"),
        css::parse_color("rgb(128, 0, 128)")
    );
    assert_eq!(
        styles.color_for(node, "border-top-color"),
        css::parse_color("rgb(128, 128, 128)")
    );
}
