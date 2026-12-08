//! Probes for features that draw pictures: inline `<svg>` paint properties
//! and `url()` background images. The display list only names a picture,
//! so these probes rasterize through the render crate and compare pixels
//! instead of display lists.

use std::panic::{AssertUnwindSafe, catch_unwind};

use layout::ImageKey;
use render::{Compositor, FontCollection, ImageStore};

use super::Verdict;

/// Edge length of the probe frame, in CSS pixels.
const SIZE: u32 = 16;

/// A full-size square icon whose shape has no `fill` attribute, so only CSS
/// can color it.
const ICON: &str = "<!DOCTYPE html><html><body style=\"margin:0\">\
<svg id=\"v\" width=\"16\" height=\"16\" viewBox=\"0 0 8 8\" style=\"display:block\">\
<path id=\"t\" d=\"M0 0h8v8H0z\"></path></svg></body></html>";

/// A 16px-square block to put a background on.
const BLOCK: &str = "<!DOCTYPE html><html><body style=\"margin:0\">\
<div id=\"t\" style=\"height:16px\"></div></body></html>";

/// The picture `url(probe.svg)` loads: 4x4 CSS pixels, its top half red and
/// its bottom half blue, like a two-icon sprite.
const SPRITE: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"4\" height=\"4\">\
<rect width=\"4\" height=\"2\" fill=\"#f00\"/><rect y=\"2\" width=\"4\" height=\"2\" fill=\"#00f\"/></svg>";

/// Styles, lays out, paints, and rasterizes `html` with the author style
/// sheet `css` and the sprite stored as `probe.svg` (and as the bitmap
/// `probe.png`), returning the RGBA of
/// the pixel at `(x, y)`. `None` when any stage panics.
fn pixel_at(html: &str, css: &str, (x, y): (u32, u32)) -> Option<[u8; 4]> {
    catch_unwind(AssertUnwindSafe(|| {
        let document = html::parse_raw_html(html);
        let styles = css::style_document(&document, &[css::parse_stylesheet(css)]);
        let mut images = ImageStore::new();
        images.insert_encoded(ImageKey::Src("probe.svg".into()), SPRITE.as_bytes());
        if let Some(png) = sprite_png() {
            images.insert_encoded(ImageKey::Src("probe.png".into()), &png);
        }
        images.insert_inline_svgs(&document, &styles);
        let fonts = FontCollection::default();
        let viewport = layout::Size {
            width: SIZE as f32,
            height: SIZE as f32,
        };
        let tree =
            layout::layout_document_with_images(&document, &styles, viewport, &fonts, &images);
        let list = paint::paint_document(&tree);
        let frame = Compositor::new(SIZE, SIZE).compose_page(&list, &fonts, &images, 1.0);
        let offset = ((y * frame.width + x) * 4) as usize;
        let mut rgba = [0; 4];
        rgba.copy_from_slice(&frame.pixels[offset..offset + 4]);
        rgba
    }))
    .ok()
}

const RED: [u8; 4] = [255, 0, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const WHITE: [u8; 4] = [255, 255, 255, 255];

/// Whether a style sheet's `fill` (here `currentColor` from an inherited
/// `color`) colors an inline SVG shape.
pub(crate) fn fill_paints_svg_shapes() -> Verdict {
    let center = (SIZE / 2, SIZE / 2);
    match (
        pixel_at(ICON, "svg{color:#ff0000}#t{fill:currentColor}", center),
        pixel_at(ICON, "#t{fill:#0000ff}", center),
    ) {
        (Some(current), Some(blue)) => (current == RED && blue == BLUE).into(),
        _ => Verdict::Broken,
    }
}

/// Whether a loaded `url()` background image paints, placed by
/// `background-position` (a sprite offset) and limited by
/// `background-repeat`.
pub(crate) fn url_backgrounds_paint() -> Verdict {
    let css = "#t{background:url(probe.svg) 0 -2px repeat-x}";
    match (
        pixel_at(BLOCK, css, (1, 0)),
        pixel_at(BLOCK, css, (13, 1)),
        pixel_at(BLOCK, css, (1, 3)),
    ) {
        (Some(first), Some(repeated), Some(below)) => {
            (first == BLUE && repeated == BLUE && below == WHITE).into()
        }
        _ => Verdict::Broken,
    }
}

/// A 16x8 picture box showing the 4x4 bitmap sprite, for `object-fit`
/// probes. A bitmap stretches where SVG would keep its aspect ratio.
const PICTURE: &str = "<!DOCTYPE html><html><body style=\"margin:0\">\
<img id=\"t\" src=\"probe.png\" style=\"display:block;width:16px;height:8px\"></body></html>";

/// The sprite as a 4x4 PNG: its top half red and its bottom half blue.
fn sprite_png() -> Option<Vec<u8>> {
    let pixels = (0..16)
        .flat_map(|index| if index < 8 { RED } else { BLUE })
        .collect();
    render::Frame {
        width: 4,
        height: 4,
        pixels,
    }
    .encode_png()
}

/// Whether `object-fit: contain` letterboxes a picture instead of
/// stretching it: the sprite is scaled to 8x8 and centered, leaving the
/// left edge unpainted.
pub(crate) fn object_fit_paints() -> Verdict {
    let css = "#t{object-fit:contain}";
    match (
        pixel_at(PICTURE, "", (1, 1)),
        pixel_at(PICTURE, css, (1, 1)),
        pixel_at(PICTURE, css, (6, 1)),
    ) {
        (Some(stretched), Some(edge), Some(inside)) => {
            (stretched == RED && edge != RED && inside == RED).into()
        }
        _ => Verdict::Broken,
    }
}

/// Whether `object-position` moves a letterboxed picture: at `left`, the
/// 8x8 sprite starts at the box's left edge.
pub(crate) fn object_position_paints() -> Verdict {
    let css = "#t{object-fit:contain;object-position:left}";
    match (
        pixel_at(PICTURE, css, (1, 1)),
        pixel_at(PICTURE, css, (13, 1)),
    ) {
        (Some(left), Some(right)) => (left == RED && right != RED).into(),
        _ => Verdict::Broken,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn object_fit_and_position_are_observed() {
        assert_eq!(object_fit_paints(), Verdict::Works);
        assert_eq!(object_position_paints(), Verdict::Works);
    }

    #[test]
    fn css_fill_is_observed_on_inline_svg() {
        assert_eq!(fill_paints_svg_shapes(), Verdict::Works);
    }

    #[test]
    fn url_background_sprites_are_observed() {
        assert_eq!(url_backgrounds_paint(), Verdict::Works);
    }
}
