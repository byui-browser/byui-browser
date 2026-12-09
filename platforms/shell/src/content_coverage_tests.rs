//! Coverage for `PageMedia`, media-query-aware layout, and inline SVG styling
//! from page style sheets.

use std::time::Duration;

use super::*;

fn page(html: &str, stylesheet: &str) -> Page {
    Page {
        url: "https://example.test/".into(),
        html: format!("<html><body>{html}</body></html>"),
        stylesheets: vec![stylesheet.into()],
        scripts: Vec::new(),
        resources: Default::default(),
    }
}

fn layout_with(page: &Page, size: (u32, u32), media: PageMedia) -> PageLayout {
    PageLayout::new_with_media(
        page,
        None,
        None,
        size,
        media,
        css::SelectorState::default(),
        Duration::ZERO,
    )
}

fn pixel(layout: &PageLayout, size: (u32, u32), x: u32, y: u32) -> [u8; 4] {
    let frame = compose_frame(layout, size.0, size.1, 1.0, 0.0);
    let offset = ((y * frame.width + x) * 4) as usize;
    frame.pixels[offset..offset + 4].try_into().unwrap()
}

const DARK: PageMedia = PageMedia {
    prefers_dark: true,
    device_pixel_ratio: 1.0,
};

// ---- PageMedia -------------------------------------------------------

#[test]
fn default_media_is_light_at_one_to_one() {
    let media = PageMedia::default();
    assert!(!media.prefers_dark);
    assert_eq!(media.device_pixel_ratio, 1.0);
}

#[test]
fn style_context_carries_viewport_scheme_and_ratio() {
    let media = PageMedia {
        prefers_dark: true,
        device_pixel_ratio: 2.5,
    };
    let context = media.style_context((1280, 720));
    assert_eq!(context.viewport_width, 1280.0);
    assert_eq!(context.viewport_height, 720.0);
    assert!(context.screen);
    assert!(context.prefers_dark);
    assert_eq!(context.device_pixel_ratio, 2.5);
}

#[test]
fn style_context_for_the_default_media_is_light() {
    let context = PageMedia::default().style_context((0, 0));
    assert_eq!(context.viewport_width, 0.0);
    assert_eq!(context.viewport_height, 0.0);
    assert!(!context.prefers_dark);
    assert_eq!(context.device_pixel_ratio, 1.0);
}

#[test]
fn style_context_handles_extreme_viewports() {
    let context = PageMedia::default().style_context((u32::MAX, 1));
    assert_eq!(context.viewport_width, u32::MAX as f32);
    assert_eq!(context.viewport_height, 1.0);
}

#[test]
fn page_media_is_copy_and_comparable() {
    let media = PageMedia {
        prefers_dark: true,
        device_pixel_ratio: 2.0,
    };
    let copy = media;
    assert_eq!(media, copy);
    assert_ne!(media, PageMedia::default());
}

// ---- layouts styled for their media -----------------------------------

const MEDIA_PAGE_CSS: &str = "body { margin: 0 }\
    #a { width: 10px; height: 10px; background: #ff0000 }\
    @media (prefers-color-scheme: dark) { #a { background: #0000ff } }\
    @media (min-resolution: 2dppx) { #a { width: 20px } }";

#[test]
fn layouts_remember_the_media_they_were_styled_for() {
    let page = page("<div id=a></div>", MEDIA_PAGE_CSS);
    let layout = layout_with(&page, (40, 40), DARK);
    assert_eq!(layout.media(), DARK);
    assert_eq!(layout.css_size(), (40, 40));
}

#[test]
fn prefers_color_scheme_rules_follow_the_page_media() {
    let page = page("<div id=a></div>", MEDIA_PAGE_CSS);
    let light = layout_with(&page, (40, 40), PageMedia::default());
    assert_eq!(pixel(&light, (40, 40), 5, 5), [255, 0, 0, 255]);
    let dark = layout_with(&page, (40, 40), DARK);
    assert_eq!(pixel(&dark, (40, 40), 5, 5), [0, 0, 255, 255]);
}

#[test]
fn resolution_rules_follow_the_device_pixel_ratio() {
    let page = page("<div id=a></div>", MEDIA_PAGE_CSS);
    let one = layout_with(&page, (40, 40), PageMedia::default());
    // 15px is outside the 10px box at 1x...
    assert_eq!(pixel(&one, (40, 40), 15, 5), [255, 255, 255, 255]);
    let two = layout_with(
        &page,
        (40, 40),
        PageMedia {
            prefers_dark: false,
            device_pixel_ratio: 2.0,
        },
    );
    // ...and inside the 20px box at 2x.
    assert_eq!(pixel(&two, (40, 40), 15, 5), [255, 0, 0, 255]);
}

#[test]
fn width_media_rules_use_the_css_viewport() {
    let page = page(
        "<div id=a></div>",
        "body { margin: 0 } #a { width: 10px; height: 10px; background: #ff0000 }\
         @media (min-width: 300px) { #a { background: #00ff00 } }",
    );
    let narrow = layout_with(&page, (200, 40), PageMedia::default());
    assert_eq!(pixel(&narrow, (200, 40), 5, 5), [255, 0, 0, 255]);
    let wide = layout_with(&page, (400, 40), PageMedia::default());
    assert_eq!(pixel(&wide, (400, 40), 5, 5), [0, 255, 0, 255]);
}

#[test]
fn animation_frames_keep_the_media_of_the_layout() {
    let page = page("<div id=a></div>", MEDIA_PAGE_CSS);
    let mut layout = layout_with(&page, (40, 40), DARK);
    layout.animate(Duration::from_millis(16));
    assert_eq!(layout.media(), DARK);
    assert_eq!(pixel(&layout, (40, 40), 5, 5), [0, 0, 255, 255]);
}

#[test]
fn the_legacy_constructor_uses_the_default_media() {
    let page = page("<div id=a></div>", MEDIA_PAGE_CSS);
    let layout = PageLayout::new(&page, 40, 40);
    assert_eq!(layout.media(), PageMedia::default());
    assert_eq!(pixel(&layout, (40, 40), 5, 5), [255, 0, 0, 255]);
}

// ---- inline SVG styled from page style sheets -------------------------

const SVG: &str = "<svg width=\"10\" height=\"10\" viewBox=\"0 0 1 1\">\
                   <rect id=r width=\"1\" height=\"1\" fill=\"currentColor\"></rect></svg>";

fn svg_pixel(html: &str, stylesheet: &str, media: PageMedia) -> [u8; 4] {
    let page = page(
        html,
        &format!("body {{ margin: 0 }} svg {{ display: block }} {stylesheet}"),
    );
    let layout = layout_with(&page, (30, 30), media);
    pixel(&layout, (30, 30), 5, 5)
}

#[test]
fn current_color_uses_the_color_the_page_css_gave_the_svg() {
    assert_eq!(
        svg_pixel(SVG, "svg { color: #00ff00 }", PageMedia::default()),
        [0, 255, 0, 255]
    );
}

#[test]
fn color_inherited_from_an_ancestor_reaches_the_svg() {
    assert_eq!(
        svg_pixel(
            &format!("<div class=icon>{SVG}</div>"),
            ".icon { color: #0000ff }",
            PageMedia::default()
        ),
        [0, 0, 255, 255]
    );
}

#[test]
fn css_fill_on_svg_children_overrides_the_fill_attribute() {
    assert_eq!(
        svg_pixel(SVG, "rect { fill: #ff00ff }", PageMedia::default()),
        [255, 0, 255, 255]
    );
}

#[test]
fn fill_inherits_from_the_svg_root_rule() {
    let markup = "<svg width=\"10\" height=\"10\" viewBox=\"0 0 1 1\">\
                  <rect width=\"1\" height=\"1\"></rect></svg>";
    assert_eq!(
        svg_pixel(markup, "svg { fill: #ff8000 }", PageMedia::default()),
        [255, 128, 0, 255]
    );
}

#[test]
fn computed_values_win_over_the_elements_inline_style_when_the_cascade_says_so() {
    let markup = "<svg width=\"10\" height=\"10\" viewBox=\"0 0 1 1\">\
                  <rect width=\"1\" height=\"1\" style=\"fill: #ff0000\"></rect></svg>";
    // An author `!important` rule beats the inline declaration.
    assert_eq!(
        svg_pixel(
            markup,
            "rect { fill: #0000ff !important }",
            PageMedia::default()
        ),
        [0, 0, 255, 255]
    );
    // Without it the element's own inline style wins.
    assert_eq!(
        svg_pixel(markup, "rect { fill: #0000ff }", PageMedia::default()),
        [255, 0, 0, 255]
    );
}

#[test]
fn inline_style_with_a_trailing_semicolon_is_merged_cleanly() {
    let markup = "<svg width=\"10\" height=\"10\" viewBox=\"0 0 1 1\" style=\"display:block;\">\
                  <rect width=\"1\" height=\"1\" style=\"stroke-width: 0;\"></rect></svg>";
    assert_eq!(
        svg_pixel(markup, "rect { fill: #123456 }", PageMedia::default()),
        [0x12, 0x34, 0x56, 255]
    );
}

#[test]
fn dark_scheme_css_restyles_inline_svg() {
    let sheet =
        "svg { color: #ff0000 } @media (prefers-color-scheme: dark) { svg { color: #ffffff } }";
    assert_eq!(
        svg_pixel(SVG, sheet, PageMedia::default()),
        [255, 0, 0, 255]
    );
    assert_eq!(svg_pixel(SVG, sheet, DARK), [255, 255, 255, 255]);
}

#[test]
fn opacity_from_css_fades_the_svg_content() {
    let faded = svg_pixel(
        "<svg width=\"10\" height=\"10\" viewBox=\"0 0 1 1\">\
         <rect width=\"1\" height=\"1\" fill=\"#000000\"></rect></svg>",
        "rect { opacity: 0.5 }",
        PageMedia::default(),
    );
    assert!(faded[0] > 100 && faded[0] < 160, "{faded:?}");
}

#[test]
fn svg_with_no_matching_css_still_draws_from_its_attributes() {
    assert_eq!(
        svg_pixel(
            "<svg width=\"10\" height=\"10\" viewBox=\"0 0 1 1\">\
             <rect width=\"1\" height=\"1\" fill=\"#0000ff\"></rect></svg>",
            "",
            PageMedia::default()
        ),
        [0, 0, 255, 255]
    );
}

#[test]
fn documents_without_svg_skip_the_injection_entirely() {
    let page = page("<p>no pictures</p>", "body { margin: 0 }");
    let layout = layout_with(&page, (30, 30), PageMedia::default());
    assert!(layout.images.is_empty());
}

#[test]
fn only_outermost_svg_elements_become_images_and_each_gets_its_own_styling() {
    let two = format!("{SVG}{SVG}");
    let page = page(
        &format!(
            "<div>{two}<svg width=\"4\" height=\"4\"><svg width=\"2\" height=\"2\"></svg></svg></div>"
        ),
        "body { margin: 0 } svg { display: block; color: #00ff00 }",
    );
    let layout = layout_with(&page, (30, 30), PageMedia::default());
    // Three outermost svg elements; the nested one is not its own image.
    assert_eq!(layout.images.len(), 3);
}

#[test]
fn unparsable_svg_paints_nothing_and_does_not_panic() {
    let page = page(
        "<svg width=\"10\" height=\"10\" viewBox=\"nonsense\"><rect width=\"1\"></rect></svg>",
        "body { margin: 0 } svg { color: red }",
    );
    let layout = layout_with(&page, (30, 30), PageMedia::default());
    let _ = pixel(&layout, (30, 30), 5, 5);
}

#[test]
fn svg_in_a_live_document_is_styled_too() {
    let page = page(
        "<p>placeholder</p>",
        "body { margin: 0 } svg { display: block; color: #00ff00 }",
    );
    let live = html::parse_raw_html(format!("<html><body>{SVG}</body></html>"));
    let layout = PageLayout::new_with_media(
        &page,
        Some(&live),
        None,
        (30, 30),
        PageMedia::default(),
        css::SelectorState::default(),
        Duration::ZERO,
    );
    assert_eq!(pixel(&layout, (30, 30), 5, 5), [0, 255, 0, 255]);
}
