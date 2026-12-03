//! Public integration tests for CSS cascade and computed styles.

use css::{
    ComputedStyles, Declaration, PseudoElement, StyleContext, parse_stylesheet,
    prepare_style_cache, style_document, style_document_with_cache, style_document_with_context,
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
    let document = parse_raw_html("<p id='target'>Hello</p>".into());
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
fn selector_measurement_counts_candidates_and_stateful_matches() {
    let document = parse_raw_html(
        "<article class='card'><p id='hovered' class='label'>One</p></article>
         <p class='label'>Two</p>"
            .into(),
    );
    let sheet = parse_stylesheet(
        ".card > .label { color: red; }
         .missing .label { color: blue; }
         .label:hover { color: green; }
         .label::before { content: 'label'; }
         .unused { color: gray; }",
    );
    let cache = prepare_style_cache(&[sheet]);
    let baseline =
        css::measure_selector_matching(&document, &prepare_style_cache(&[]), Default::default());
    let resting = css::measure_selector_matching(&document, &cache, Default::default());
    let hovering = css::measure_selector_matching(
        &document,
        &cache,
        css::SelectorState {
            hovered: document.get_element_by_id("hovered"),
            ..Default::default()
        },
    );

    assert_eq!(resting.elements, baseline.elements);
    assert_eq!(resting.indexed_selectors, baseline.indexed_selectors + 5);
    assert_eq!(resting.candidates_checked, baseline.candidates_checked + 8);
    assert_eq!(resting.matches, baseline.matches + 3);
    assert_eq!(hovering.candidates_checked, resting.candidates_checked);
    assert_eq!(hovering.matches, resting.matches + 1);
}

#[test]
fn supports_applies_only_supported_declarations() {
    let document = parse_raw_html(
        "<div id='supported'></div><div id='unsupported'></div><div id='negated'></div>".into(),
    );
    let sheet = parse_stylesheet(
        "@supports (display: flex) { #supported { color: green; } }
         @supports (display: made-up) { #unsupported { color: red; } }
         @supports not (display: made-up) { #negated { color: blue; } }",
    );
    let styles = style_document(&document, &[sheet]);

    assert_eq!(
        value(&styles, &document, "supported", "color").as_deref(),
        Some("green")
    );
    assert_ne!(
        value(&styles, &document, "unsupported", "color").as_deref(),
        Some("red")
    );
    assert_eq!(
        value(&styles, &document, "negated", "color").as_deref(),
        Some("blue")
    );
}

#[test]
fn supports_combines_conditions_with_and_and_or() {
    let document =
        parse_raw_html("<div id='and'></div><div id='or'></div><div id='failed'></div>".into());
    let sheet = parse_stylesheet(
        "@supports (display: flex) and (color: red) { #and { color: green; } }
         @supports (display: made-up) or (display: flex) { #or { color: blue; } }
         @supports (display: made-up) and (color: red) { #failed { color: red; } }",
    );
    let styles = style_document(&document, &[sheet]);

    assert_eq!(
        value(&styles, &document, "and", "color").as_deref(),
        Some("green")
    );
    assert_eq!(
        value(&styles, &document, "or", "color").as_deref(),
        Some("blue")
    );
    assert_ne!(
        value(&styles, &document, "failed", "color").as_deref(),
        Some("red")
    );
}

#[test]
fn inline_styles_override_normal_author_styles() {
    let document = parse_raw_html("<p id='target' style='color: blue'>Hello</p>".into());
    let sheet = parse_stylesheet("p { color: red; }");
    let styles = style_document(&document, &[sheet]);

    assert_eq!(
        value(&styles, &document, "target", "color").as_deref(),
        Some("blue")
    );
}

#[test]
fn important_declarations_override_normal_declarations() {
    let document = parse_raw_html("<p id='target' class='item'>Hello</p>".into());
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
    let document = parse_raw_html("<p id='target' class='item'>Hello</p>".into());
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
    let document = parse_raw_html("<p id='target'>Hello</p>".into());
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
        "<div id='parent' style='color: red; font-size: 20px'><p id='child'>Hello</p></div>".into(),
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
        "<div id='parent' style='font-size: 20px; letter-spacing: .1em'><p id='child' style='font-size: 10px'>Hello</p><p id='override' style='font-size: 10px; letter-spacing: .3em'>World</p></div>".into(),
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
    let document = parse_raw_html("<p id='target' style='letter-spacing: normal'>Hello</p>".into());
    let styles = style_document(&document, &[]);

    assert_eq!(
        value(&styles, &document, "target", "letter-spacing").as_deref(),
        Some("0px")
    );
}

#[test]
fn unicode_values_do_not_interrupt_style_computation() {
    let document = parse_raw_html(
        "<div style='font-size: 20px'><p id='target'>Hello</p></div><p id='other'>World</p>".into(),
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
fn resolves_css_wide_keywords() {
    let document = parse_raw_html(
        "<div id='parent' style='color: red; margin-left: 5px'><p id='child' style='color: initial; margin-left: inherit'>Hello</p></div>".into()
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
    let document = parse_raw_html("<my-widget id='custom'></my-widget>".into());
    let sheet = parse_stylesheet("my-widget { color: red; }");
    let styles = style_document(&document, &[sheet]);

    assert_eq!(
        value(&styles, &document, "custom", "color").as_deref(),
        Some("red")
    );
}

#[test]
fn computed_styles_expose_declarations_and_parsed_colors() {
    let document = parse_raw_html("<p id='target'>Hello</p>".into());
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
    let document = parse_raw_html("<p id='target'>Hello</p>".into());
    let sheet = parse_stylesheet("@media (min-width: 600px) { p { font-size: 2vw; } }");
    let styles = style_document_with_context(
        &document,
        &[sheet],
        StyleContext {
            viewport_width: 800.0,
            viewport_height: 600.0,
            screen: true,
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
        "<div><h1 id='h' class='result'><span>FAIL</span></h1><p id='p'>x</p></div>".into(),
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
    let document = parse_raw_html("<p id='target'>Hello</p>".into());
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
    let document = parse_raw_html("<div id='parent'><p id='child'>Hello</p></div>".into());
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
    let document = parse_raw_html("<p id='target'>Hello</p>".into());
    let sheet = parse_stylesheet(
        "p { --first: var(--second); --second: var(--first); width: var(--first); }",
    );
    let styles = style_document(&document, &[sheet]);

    assert_eq!(value(&styles, &document, "target", "width"), None);
}

#[test]
fn cached_styles_match_uncached_styles() {
    let document =
        parse_raw_html("<main id='main'><p id='target' class='selected'>Hello</p></main>".into());
    let sheet = parse_stylesheet(
        "main { margin: 2px; } p { color: red; } p.selected { margin: 4px; padding: 3px; }",
    );
    let cache = prepare_style_cache(std::slice::from_ref(&sheet));
    let uncached = style_document(&document, std::slice::from_ref(&sheet));
    let cached = style_document_with_cache(
        &document,
        &[sheet],
        &cache,
        Default::default(),
        Default::default(),
    );

    for id in ["main", "target"] {
        for property in ["margin-top", "color", "padding-top"] {
            assert_eq!(
                value(&cached, &document, id, property),
                value(&uncached, &document, id, property),
                "cached value differs for #{id} {property}"
            );
        }
    }
}

#[test]
fn cached_inline_styles_follow_attribute_edits_and_inherited_values() {
    let mut document = parse_raw_html(
        "<div id='parent' style='--accent: blue'>\
         <p id='target' style='broken; color: var(--accent) !important; margin: 4px'>Hello</p>\
         </div>"
            .into(),
    );
    let sheets = [parse_stylesheet("p { color: red !important; margin: 2px }")];
    let cache = prepare_style_cache(&sheets);
    let parent = document.get_element_by_id("parent").unwrap();
    let target = document.get_element_by_id("target").unwrap();
    let check = |document: &html::HTMLDocument, color, margin| {
        let cached = style_document_with_cache(
            document,
            &sheets,
            &cache,
            Default::default(),
            Default::default(),
        );
        assert_eq!(cached.styles, style_document(document, &sheets).styles);
        assert_eq!(cached.value_for(target, "color"), Some(color));
        assert_eq!(cached.value_for(target, "margin-top"), Some(margin));
    };

    check(&document, "blue", "4px");
    document
        .set_attribute(parent, "style", "--accent: green")
        .unwrap();
    check(&document, "green", "4px");
    document
        .set_attribute(target, "style", "color: purple !important; margin: 6px")
        .unwrap();
    check(&document, "purple", "6px");
    assert!(document.remove_attribute(target, "style").unwrap());
    check(&document, "red", "2px");
    document
        .set_attribute(
            target,
            "style",
            "broken; color: var(--accent) !important; margin: 4px",
        )
        .unwrap();
    check(&document, "green", "4px");
}
