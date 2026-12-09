//! End-to-end pixels for radial, conic, repeating gradients and `image-set()`
//! and `color-mix()` colors, through layout, paint, and the compositor.

use layout::{Size, layout_document};
use render::{BitmapFont, Compositor, Frame};

const SIZE: u32 = 100;

fn render(style: &str) -> Frame {
    let document = html::parse_raw_html("<html><body><div id=t></div></body></html>");
    let css = format!("body {{ margin: 0 }} #t {{ width: 100px; height: 100px; {style} }}");
    let styles = css::style_document(&document, &[css::parse_stylesheet(&css)]);
    let tree = layout_document(
        &document,
        &styles,
        Size {
            width: SIZE as f32,
            height: SIZE as f32,
        },
        &BitmapFont,
    );
    Compositor::new(SIZE, SIZE).compose_paint(&paint::paint_document(&tree))
}

fn pixel(frame: &Frame, x: u32, y: u32) -> [u8; 3] {
    let offset = ((y * frame.width + x) * 4) as usize;
    [
        frame.pixels[offset],
        frame.pixels[offset + 1],
        frame.pixels[offset + 2],
    ]
}

#[track_caller]
fn assert_near(actual: [u8; 3], expected: [u8; 3]) {
    assert!(
        actual
            .iter()
            .zip(expected)
            .all(|(a, e)| a.abs_diff(e) <= 12),
        "pixel is {actual:?}, expected about {expected:?}"
    );
}

#[test]
fn radial_gradients_paint_from_the_center_outward() {
    let frame = render("background: radial-gradient(circle closest-side, red, blue)");
    assert_near(pixel(&frame, 50, 50), [255, 0, 0]);
    assert_near(pixel(&frame, 99, 50), [0, 0, 255]);
    assert_near(pixel(&frame, 50, 99), [0, 0, 255]);
    // Halfway out is halfway between the colors.
    assert_near(pixel(&frame, 75, 50), [128, 0, 128]);
}

#[test]
fn radial_position_and_hard_stops_apply() {
    let frame = render("background: radial-gradient(circle 20px at 25px 25px, red 50%, blue 50%)");
    assert_near(pixel(&frame, 25, 25), [255, 0, 0]);
    assert_near(pixel(&frame, 25, 40), [0, 0, 255]);
    assert_near(pixel(&frame, 90, 90), [0, 0, 255]);
}

#[test]
fn conic_gradients_sweep_clockwise_from_the_top() {
    let frame = render("background: conic-gradient(red 50%, blue 50%)");
    // The right half is red (0 to 180 degrees); the left half is blue.
    assert_near(pixel(&frame, 80, 50), [255, 0, 0]);
    assert_near(pixel(&frame, 20, 50), [0, 0, 255]);
    let frame = render("background: conic-gradient(from 90deg, red 50%, blue 50%)");
    assert_near(pixel(&frame, 50, 80), [255, 0, 0]);
    assert_near(pixel(&frame, 50, 20), [0, 0, 255]);
}

#[test]
fn repeating_gradients_repeat_their_stops() {
    let frame =
        render("background: repeating-linear-gradient(to right, red 0 10px, blue 10px 20px)");
    for (x, expected) in [
        (5, [255, 0, 0]),
        (15, [0, 0, 255]),
        (25, [255, 0, 0]),
        (95, [0, 0, 255]),
    ] {
        assert_near(pixel(&frame, x, 50), expected);
    }
    let frame = render("background: repeating-radial-gradient(circle, red 0 10px, blue 10px 20px)");
    assert_near(pixel(&frame, 50, 55), [255, 0, 0]);
    assert_near(pixel(&frame, 50, 65), [0, 0, 255]);
    assert_near(pixel(&frame, 50, 75), [255, 0, 0]);
}

#[test]
fn image_set_paints_its_gradient_candidate_and_color_mix_works_in_stops() {
    let frame = render("background-image: image-set(linear-gradient(red, red) 1x)");
    assert_near(pixel(&frame, 50, 50), [255, 0, 0]);
    let frame = render(
        "background-image: linear-gradient(color-mix(in srgb, red, blue), color-mix(in srgb, red, blue))",
    );
    assert_near(pixel(&frame, 50, 50), [128, 0, 128]);
}
