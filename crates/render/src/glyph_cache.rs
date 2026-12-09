//! Rasterized glyph coverage cached per font, so text is not rasterized
//! again on every frame.
//!
//! A page repaints on every scroll step and hover change, and most of its
//! pixels are text. Rasterizing a glyph outline is far slower than blending
//! a stored coverage mask, so [`GlyphCache`] keeps each glyph's mask the
//! first time it is drawn at a size and sub-pixel position.

use std::collections::HashMap;

/// Sub-pixel positions per device pixel that glyphs are rasterized at.
///
/// Glyph origins are rounded to the nearest quarter pixel, so each glyph
/// has at most four horizontal (and four vertical) cached variants per
/// size. This moves an unsnapped glyph by at most 1/8 pixel, which is how
/// other browsers bound their glyph caches too.
pub(crate) const SUBPIXEL_STEPS: f32 = 4.0;

/// The most masks one font keeps. When a new mask would exceed it the
/// cache is emptied and refilled with what the next frames draw, which
/// bounds memory on pages that use many sizes without tracking use order.
const MAX_ENTRIES: usize = 8192;

/// One glyph's anti-aliased coverage, rasterized at one size and sub-pixel
/// offset.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct GlyphMask {
    /// Device pixels from the glyph origin's whole-pixel part to the mask's
    /// left column.
    pub(crate) left: i32,
    /// Device pixels from the baseline's whole-pixel part to the mask's top
    /// row.
    pub(crate) top: i32,
    /// Mask width in device pixels.
    pub(crate) width: usize,
    /// Mask height in device pixels.
    pub(crate) height: usize,
    /// Row-major coverage in `0.0..=1.0`, `width * height` values.
    pub(crate) coverage: Vec<f32>,
}

/// What a cached glyph is keyed by: glyph id, the [`ab_glyph::PxScale`]'s
/// bits, and the quantized sub-pixel offset in `0..SUBPIXEL_STEPS`.
type GlyphKey = (u16, u32, u32, u8, u8);

/// Coverage masks for one font's glyphs; see the module docs.
///
/// `None` entries remember glyphs that have no outline (spaces, for
/// example) so they are not looked up in the font again.
#[derive(Debug, Default)]
pub(crate) struct GlyphCache {
    masks: HashMap<GlyphKey, Option<GlyphMask>>,
}

impl GlyphCache {
    /// The mask for `id` of `font` at `scale`, with its origin offset
    /// `subpixel` (each in quarter pixels, `0..SUBPIXEL_STEPS`) right of
    /// and below a whole device pixel, rasterizing and storing it the
    /// first time. Returns `None` for glyphs without an outline.
    pub(crate) fn mask(
        &mut self,
        font: &ab_glyph::FontArc,
        id: ab_glyph::GlyphId,
        scale: ab_glyph::PxScale,
        subpixel: (u8, u8),
    ) -> Option<&GlyphMask> {
        let key = (
            id.0,
            scale.x.to_bits(),
            scale.y.to_bits(),
            subpixel.0,
            subpixel.1,
        );
        if !self.masks.contains_key(&key) && self.masks.len() >= MAX_ENTRIES {
            log::debug!("glyph cache full ({MAX_ENTRIES} masks); clearing it");
            self.masks.clear();
        }
        self.masks
            .entry(key)
            .or_insert_with(|| rasterize(font, id, scale, subpixel))
            .as_ref()
    }

    /// How many glyph variants (with or without an outline) are cached.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.masks.len()
    }
}

/// Rasterizes `id` with its origin at `subpixel` quarter pixels past
/// `(0, 0)`.
fn rasterize(
    font: &ab_glyph::FontArc,
    id: ab_glyph::GlyphId,
    scale: ab_glyph::PxScale,
    subpixel: (u8, u8),
) -> Option<GlyphMask> {
    use ab_glyph::Font;
    let origin = ab_glyph::point(
        f32::from(subpixel.0) / SUBPIXEL_STEPS,
        f32::from(subpixel.1) / SUBPIXEL_STEPS,
    );
    let outline = font.outline_glyph(id.with_scale_and_position(scale, origin))?;
    let bounds = outline.px_bounds();
    let width = bounds.width().max(0.0) as usize;
    let height = bounds.height().max(0.0) as usize;
    let mut coverage = vec![0.0_f32; width * height];
    outline.draw(|gx, gy, value| {
        if let Some(cell) = coverage.get_mut(gy as usize * width + gx as usize) {
            *cell = value.clamp(0.0, 1.0);
        }
    });
    Some(GlyphMask {
        left: bounds.min.x as i32,
        top: bounds.min.y as i32,
        width,
        height,
        coverage,
    })
}

/// Splits a device-pixel coordinate into its whole pixel and the nearest
/// quarter-pixel step past it, carrying into the next pixel when the
/// fraction rounds up to a whole one.
pub(crate) fn split_subpixel(value: f32) -> (i64, u8) {
    let whole = value.floor();
    let step = ((value - whole) * SUBPIXEL_STEPS).round();
    if step >= SUBPIXEL_STEPS {
        (whole as i64 + 1, 0)
    } else {
        (whole as i64, step as u8)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_subpixel_rounds_to_quarter_pixels_and_carries() {
        assert_eq!(split_subpixel(3.0), (3, 0));
        assert_eq!(split_subpixel(3.3), (3, 1));
        assert_eq!(split_subpixel(3.5), (3, 2));
        assert_eq!(split_subpixel(3.9), (4, 0));
        assert_eq!(split_subpixel(-0.3), (-1, 3));
    }
}
