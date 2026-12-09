//! End-to-end tests for background layers: HTML and CSS in, pixels out,
//! through layout, paint, and the software compositor.

use layout::{LayoutTree, Size, layout_document};
use render::{BitmapFont, Compositor, Frame};

const WIDTH: u32 = 100;
const HEIGHT: u32 = 100;

const WHITE: [u8; 3] = [255, 255, 255];
const RED: [u8; 3] = [255, 0, 0];
const LIME: [u8; 3] = [0, 255, 0];
const BLUE: [u8; 3] = [0, 0, 255];

fn lay_out(html: &str, css: &str) -> LayoutTree {
    let document = html::parse_raw_html(format!("<html><body>{html}</body></html>"));
    let css = format!("body {{ margin: 0 }} {css}");
    let styles = css::style_document(&document, &[css::parse_stylesheet(&css)]);
    layout_document(
        &document,
        &styles,
        Size {
            width: WIDTH as f32,
            height: HEIGHT as f32,
        },
        &BitmapFont,
    )
}

fn scrolled(html: &str, css: &str, scroll_y: f32) -> Frame {
    let list = paint::paint_document_scrolled(&lay_out(html, css), scroll_y);
    Compositor::new(WIDTH, HEIGHT).compose_paint(&list)
}

fn render(html: &str, css: &str) -> Frame {
    scrolled(html, css, 0.0)
}

/// Renders a 100x40 `<div id=t>` at the top left with the given style.
fn render_box(style: &str) -> Frame {
    render(
        "<div id=t></div>",
        &format!("#t {{ height: 40px; {style} }}"),
    )
}

/// Asserts each channel of the pixel at `(x, y)` is within 4 of `expected`.
#[track_caller]
fn assert_pixel(frame: &Frame, x: u32, y: u32, expected: [u8; 3]) {
    let offset = ((y * frame.width + x) * 4) as usize;
    let actual = &frame.pixels[offset..offset + 3];
    assert!(
        actual.iter().zip(expected).all(|(a, e)| a.abs_diff(e) <= 4),
        "pixel ({x}, {y}) is {actual:?}, expected about {expected:?}"
    );
}

#[test]
fn gradients_run_in_their_direction() {
    for (direction, first, last) in [
        ("to bottom", (50, 0), (50, 39)),
        ("to top", (50, 39), (50, 0)),
        ("to right", (0, 20), (99, 20)),
        ("270deg", (99, 20), (0, 20)),
        ("to bottom right", (0, 0), (99, 39)),
        ("to top left", (99, 39), (0, 0)),
    ] {
        let frame = render_box(&format!(
            "background-image: linear-gradient({direction}, red 10%, blue 90%)"
        ));
        assert_pixel(&frame, first.0, first.1, RED);
        assert_pixel(&frame, last.0, last.1, BLUE);
        assert_pixel(&frame, 50, 20, [128, 0, 128]);
        assert_pixel(&frame, 50, 41, WHITE);
    }
}

#[test]
fn layers_paint_above_the_color_with_the_first_on_top() {
    let frame = render_box(
        "background: linear-gradient(to right, red 25%, transparent 25%), \
         linear-gradient(to right, lime 50%, transparent 50%), blue",
    );
    assert_pixel(&frame, 10, 20, RED);
    assert_pixel(&frame, 40, 20, LIME);
    assert_pixel(&frame, 80, 20, BLUE);
}

#[test]
fn a_later_shorthand_resets_the_layers() {
    let frame = render_box("background-image: linear-gradient(red, red); background: blue");
    assert_pixel(&frame, 50, 20, BLUE);
}

#[test]
fn invalid_layers_leave_the_color_alone() {
    let frame = render_box("background-color: blue; background-image: linear-gradient(red)");
    assert_pixel(&frame, 50, 20, BLUE);
    // A `url()` layer paints nothing but keeps the layers below it.
    let frame = render_box("background: url(a.png), linear-gradient(lime, lime)");
    assert_pixel(&frame, 50, 20, LIME);
}

#[test]
fn background_layers_are_not_inherited() {
    let tree = lay_out(
        "<div id=t><p>x</p></div>",
        "#t { background-image: linear-gradient(red, blue) }",
    );
    let div = &tree.root.children[0].children[0].children[0];
    assert_eq!(div.style.background_layers.len(), 1);
    assert!(div.children[0].style.background_layers.is_empty());
}

#[test]
fn rounded_corners_clip_gradients() {
    let frame = render_box("border-radius: 20px; background: linear-gradient(red, red)");
    assert_pixel(&frame, 0, 0, WHITE);
    assert_pixel(&frame, 99, 39, WHITE);
    assert_pixel(&frame, 50, 20, RED);
    assert_pixel(&frame, 50, 0, RED);
}

#[test]
fn size_position_and_repeat_place_tiles() {
    // A 20x10 tile at (40, 20) in the 100x40 box.
    let style = "background-image: linear-gradient(red, red); background-size: 20px 10px; \
                 background-position: 40px 20px; background-color: blue;";
    for (repeat, right, below) in [
        ("no-repeat", BLUE, BLUE),
        ("repeat-x", RED, BLUE),
        ("repeat-y", BLUE, RED),
        ("repeat", RED, RED),
    ] {
        let frame = render_box(&format!("{style} background-repeat: {repeat}"));
        assert_pixel(&frame, 50, 25, RED);
        assert_pixel(&frame, 70, 25, right);
        assert_pixel(&frame, 50, 35, below);
    }
}

#[test]
fn each_tile_restarts_the_gradient() {
    let frame =
        render_box("background: linear-gradient(to right, red 50%, lime 50%) 5px 0 / 20px 100%");
    for (x, expected) in [(2, LIME), (7, RED), (17, LIME), (27, RED), (37, LIME)] {
        assert_pixel(&frame, x, 20, expected);
    }
}

#[test]
fn every_layer_has_its_own_placement() {
    let frame = render_box(
        "background: linear-gradient(red, red) left / 30px no-repeat, \
         linear-gradient(lime, lime) right top / 30px 20px no-repeat, blue",
    );
    assert_pixel(&frame, 10, 20, RED);
    assert_pixel(&frame, 50, 20, BLUE);
    assert_pixel(&frame, 90, 10, LIME);
    assert_pixel(&frame, 90, 30, BLUE);
}

#[test]
fn the_webkit_alias_sizes_like_the_standard_property() {
    let style = "background-image: linear-gradient(red 50%, blue 50%);";
    let alias = render_box(&format!("{style} -webkit-background-size: 10px 8px"));
    let standard = render_box(&format!("{style} background-size: 10px 8px"));
    let unsized_tile = render_box(style);
    assert!(alias.pixels == standard.pixels);
    assert!(alias.pixels != unsized_tile.pixels);
}

#[test]
fn a_shorthand_resets_the_placement() {
    let frame = render_box(
        "background-size: 10px; background-repeat: no-repeat; \
         background: linear-gradient(red, red)",
    );
    assert_pixel(&frame, 90, 20, RED);
}

#[test]
fn zero_sized_tiles_paint_nothing() {
    let frame = render_box("background: linear-gradient(red, red) 0 0 / 0 10px, blue");
    assert_pixel(&frame, 50, 20, BLUE);
}

#[test]
fn unrepeated_canvas_tiles_scroll_with_the_page() {
    let css = "body { background: linear-gradient(red, red) 0 60px / 100px 20px no-repeat } \
               div { height: 400px }";
    let frame = scrolled("<div></div>", css, 50.0);
    assert_pixel(&frame, 50, 5, WHITE);
    assert_pixel(&frame, 50, 20, RED);
    assert_pixel(&frame, 50, 40, WHITE);
}

#[test]
fn a_rounded_border_surrounds_an_opaque_gradient() {
    let frame = render_box(
        "border: 4px solid blue; border-radius: 20px; background: linear-gradient(red, red)",
    );
    // The corner is cut rather than covered by a square border strip.
    assert_pixel(&frame, 0, 0, WHITE);
    assert_pixel(&frame, 50, 1, BLUE);
    assert_pixel(&frame, 50, 24, RED);
}

#[test]
fn gradients_are_sized_by_the_padding_box() {
    let frame = render_box(
        "border-left: 20px solid blue; \
         background: linear-gradient(to right, red 50%, lime 50%)",
    );
    assert_pixel(&frame, 10, 20, BLUE);
    assert_pixel(&frame, 58, 20, RED);
    assert_pixel(&frame, 62, 20, LIME);
}

#[test]
fn gradients_repeat_under_translucent_borders() {
    let frame = render_box(
        "border-left: 20px solid rgba(0, 0, 255, 0); \
         background: linear-gradient(to right, red 50%, lime 50%)",
    );
    assert_pixel(&frame, 10, 20, LIME);
    assert_pixel(&frame, 25, 20, RED);
}

#[test]
fn a_gradient_alone_propagates_from_body_to_the_canvas() {
    // The tile is the 50px root box, and it repeats over the canvas.
    let css = "body { background: linear-gradient(red 50%, blue 50%) } div { height: 50px }";
    let tree = lay_out("<div></div>", css);
    assert_eq!(tree.root.style.background_layers.len(), 1);
    let frame = render("<div></div>", css);
    for (y, expected) in [(10, RED), (40, BLUE), (60, RED), (90, BLUE)] {
        assert_pixel(&frame, 50, y, expected);
    }
}

#[test]
fn the_root_background_wins_over_body() {
    let frame = render(
        "<div></div>",
        "html { background: linear-gradient(red, red) } \
         body { background: linear-gradient(blue, blue) } div { height: 50px }",
    );
    assert_pixel(&frame, 50, 25, BLUE);
    assert_pixel(&frame, 50, 75, RED);
}

#[test]
fn canvas_and_box_gradients_scroll_with_the_page() {
    let css = "body { background: linear-gradient(red 50%, blue 50%) } div { height: 400px }";
    for (scroll, expected) in [(0.0, RED), (250.0, BLUE)] {
        assert_pixel(&scrolled("<div></div>", css, scroll), 50, 50, expected);
    }
    let css = "div { height: 400px; background: linear-gradient(red 50%, blue 50%) }";
    let frame = scrolled("<div></div>", css, 150.0);
    assert_pixel(&frame, 50, 45, RED);
    assert_pixel(&frame, 50, 55, BLUE);
}

#[test]
fn off_screen_gradients_are_culled() {
    let tree = lay_out(
        "<div></div><p></p>",
        "div { height: 400px } p { margin: 0; height: 10px; background: linear-gradient(red, blue) }",
    );
    let gradients = |scroll: f32| {
        paint::paint_document_scrolled(&tree, scroll)
            .items
            .iter()
            .filter(|item| matches!(item, paint::DisplayItem::LinearGradient { .. }))
            .count()
    };
    assert_eq!(gradients(0.0), 0);
    assert_eq!(gradients(310.0), 1);
}

#[test]
fn opacity_applies_to_block_and_inline_gradients() {
    let frame = render_box("opacity: 0.5; background: linear-gradient(red, red)");
    assert_pixel(&frame, 50, 20, [255, 127, 127]);
    let frame = render(
        "<span>xxxx</span>",
        "span { opacity: 0.5; color: white; background: linear-gradient(red, red) }",
    );
    assert_pixel(&frame, 1, 8, [255, 127, 127]);
}

#[test]
fn transforms_move_gradients() {
    let frame =
        render_box("transform: translateY(50px); background: linear-gradient(red 50%, blue 50%)");
    assert_pixel(&frame, 50, 20, WHITE);
    assert_pixel(&frame, 50, 60, RED);
    assert_pixel(&frame, 50, 80, BLUE);
}

#[test]
fn current_color_stops_use_the_elements_color() {
    let frame = render_box("color: lime; background: linear-gradient(currentcolor, currentcolor)");
    assert_pixel(&frame, 50, 20, LIME);
}

#[test]
fn form_controls_with_author_gradients_drop_the_native_frame() {
    // An author background turns off the native appearance (HTML §15.5.1),
    // so the gradient fills the padding box inside the plain 2px UA border,
    // with square corners.
    let css = "input { display: block; width: 60px; height: 20px; padding: 0; \
               background-image: linear-gradient(red, red) }";
    let frame = render("<input>", css);
    let tree = lay_out("<input>", css);
    let input = &tree.root.children[0].children[0].children[0];
    assert!(!input.style.native_control_frame);
    assert_eq!(input.style.background_layers.len(), 1);
    assert_pixel(&frame, 0, 0, [78, 78, 78]);
    assert_pixel(&frame, 20, 1, [78, 78, 78]);
    assert_pixel(&frame, 20, 2, RED);
    assert_pixel(&frame, 2, 10, RED);
}

#[test]
fn variables_resolve_inside_gradients() {
    let frame = render_box("--c: red; background: linear-gradient(var(--c), var(--c))");
    assert_pixel(&frame, 50, 20, RED);
}

#[test]
fn variables_stand_for_whole_shorthand_values() {
    let frame = render_box("--bg: linear-gradient(lime, lime) blue; background: var(--bg)");
    assert_pixel(&frame, 50, 20, LIME);
    let frame = render_box(
        "--a: red; --b: blue; \
         background: linear-gradient(to right, var(--a) 50%, var(--b) 50%)",
    );
    assert_pixel(&frame, 25, 20, RED);
    assert_pixel(&frame, 75, 20, BLUE);
    // A substituted value that is invalid unsets every longhand.
    let frame = render_box("--bg: bogus; background-color: blue; background: var(--bg)");
    assert_pixel(&frame, 50, 20, WHITE);
}

#[test]
fn calc_places_and_sizes_tiles() {
    let frame = render_box(
        "background: linear-gradient(red, red) calc(100% - 10px) 0 / calc(50% - 40px) 100% \
         no-repeat, blue",
    );
    // The 10px-wide tile sits 10px from the right edge.
    assert_pixel(&frame, 75, 20, BLUE);
    assert_pixel(&frame, 85, 20, RED);
    assert_pixel(&frame, 95, 20, BLUE);
}

#[test]
fn invalid_backgrounds_leave_the_earlier_one() {
    let frame = render_box("background: blue; background: linear-gradient(red, red) bogus");
    assert_pixel(&frame, 50, 20, BLUE);
}

/// PNG bytes of a `width` x `height` picture colored by `pixel(x, y)`.
fn png_bytes(width: u32, height: u32, pixel: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        let mut data = Vec::new();
        for y in 0..height {
            for x in 0..width {
                data.extend(pixel(x, y));
            }
        }
        writer.write_image_data(&data).unwrap();
    }
    bytes
}

/// Lays out and composes `html` with `css`, drawing `url()` backgrounds
/// from `images`.
fn render_with_images(html: &str, css: &str, images: &render::ImageStore) -> Frame {
    let document = html::parse_raw_html(format!("<html><body>{html}</body></html>"));
    let css = format!("body {{ margin: 0 }} {css}");
    let styles = css::style_document(&document, &[css::parse_stylesheet(&css)]);
    let fonts = render::FontCollection::default();
    let size = Size {
        width: WIDTH as f32,
        height: HEIGHT as f32,
    };
    let tree = layout::layout_document_with_images(&document, &styles, size, &fonts, images);
    let list = paint::paint_document(&tree);
    Compositor::new(WIDTH, HEIGHT).compose_page(&list, &fonts, images, 1.0)
}

#[test]
fn url_backgrounds_paint_sprites_sizes_and_origins() {
    // A 4x8 sprite: the top half red, the bottom half blue.
    let mut images = render::ImageStore::new();
    let sprite = png_bytes(4, 8, |_, y| {
        if y < 4 {
            [255, 0, 0, 255]
        } else {
            [0, 0, 255, 255]
        }
    });
    images.insert_encoded(layout::ImageKey::Src("/img/sprite.png".into()), &sprite);

    // Google's `background: url(...) 0 -261px repeat-x` pattern: a negative
    // offset shows a lower part of the sprite, repeated across only.
    let frame = render_with_images(
        "<div id=t></div>",
        "#t { height: 10px; background: url('/img/sprite.png') 0 -4px repeat-x }",
        &images,
    );
    assert_pixel(&frame, 1, 1, BLUE);
    assert_pixel(&frame, 97, 3, BLUE);
    assert_pixel(&frame, 1, 6, WHITE);

    // `background-size` scales the picture; `auto` keeps its ratio.
    let frame = render_with_images(
        "<div id=t></div>",
        "#t { height: 40px; background: url(/img/sprite.png) no-repeat; \
         background-size: 8px auto }",
        &images,
    );
    assert_pixel(&frame, 4, 4, RED);
    assert_pixel(&frame, 4, 12, BLUE);
    assert_pixel(&frame, 4, 17, WHITE);
    assert_pixel(&frame, 9, 4, WHITE);

    // `content-box` origin and clip start the tile inside the padding.
    let frame = render_with_images(
        "<div id=t></div>",
        "#t { height: 20px; padding: 10px; background: url(/img/sprite.png) content-box }",
        &images,
    );
    assert_pixel(&frame, 5, 5, WHITE);
    assert_pixel(&frame, 11, 11, RED);
    assert_pixel(&frame, 11, 15, BLUE);

    // An image that did not load paints nothing; the color still does.
    let frame = render_with_images(
        "<div id=t></div>",
        "#t { height: 10px; background: lime url(missing.png) }",
        &images,
    );
    assert_pixel(&frame, 5, 5, LIME);
}
