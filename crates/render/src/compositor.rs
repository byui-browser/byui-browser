//! Software compositor and rasterization.

use std::ops::Range;

use crate::{
    BitmapFont, DisplayItem, FontCollection, Frame, ImageStore, OutlineFont,
    fonts::glyph,
    glyph_cache::{GlyphMask, split_subpixel},
    gradient::GradientTile,
};

/// Which fonts [`Compositor::compose_scaled`] draws text with.
#[derive(Clone, Copy)]
enum FontChoice<'a> {
    /// One font for every run.
    Single(&'a OutlineFont),
    /// The face each run's [`paint::FontId`] names.
    Collection(&'a FontCollection),
    /// The built-in [`BitmapFont`] for every run.
    Bitmap,
}

/// The slant of synthetic italic: horizontal shift per pixel of height,
/// about 14 degrees, as browsers use for synthetic oblique.
const SYNTHETIC_SLANT: f32 = 0.25;

/// Height, in device pixels, of the strips a tall frame is drawn in; see
/// [`Compositor::compose_page`]. Frames shorter than two strips are drawn
/// whole.
const STRIP_ROWS: u32 = 256;

/// The largest layer surface, in pixels, a transformed group may allocate.
/// Larger groups are drawn clipped to this many pixels around their content.
const MAX_LAYER_PIXELS: u64 = 1 << 24;

/// A drawing surface: RGBA8 pixels with straight alpha, the clip in
/// effect, and where it sits in device space.
struct Canvas {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    /// The [`paint::DisplayItem::Clip`] in effect, in this canvas's pixels.
    clip: Option<PixelBounds>,
    /// The device pixel this canvas's pixel `(0, 0)` shows. The frame's
    /// canvas is at `(0, 0)`; a layer's covers only part of device space.
    origin: (i32, i32),
    /// The rows that are kept: `pixels` holds `width * rows.len()` pixels,
    /// and drawing to any other row is ignored. All of `0..height` except
    /// for a strip of a tall frame (see [`Compositor::compose_page`]) and
    /// the layers drawn onto one.
    rows: Range<u32>,
    /// Whether to skip items that cannot reach the kept rows. Set for
    /// strips, where most items belong to other strips.
    cull: bool,
}

impl Canvas {
    /// A `width` by `height` canvas at `origin` filled with `rgba`.
    fn new(width: u32, height: u32, rgba: [u8; 4], origin: (i32, i32)) -> Self {
        Self::window(width, height, 0..height, rgba, origin)
    }

    /// A `width` by `height` canvas at `origin` that keeps only `rows`,
    /// filled with `rgba`.
    fn window(
        width: u32,
        height: u32,
        rows: Range<u32>,
        rgba: [u8; 4],
        origin: (i32, i32),
    ) -> Self {
        let rows = rows.start.min(height)..rows.end.min(height);
        Self {
            width,
            height,
            pixels: rgba.repeat(width as usize * rows.len()),
            clip: None,
            origin,
            rows,
            cull: false,
        }
    }

    /// The part of `rows` this canvas keeps; drawing loops use it to skip
    /// rows that [`Compositor::put_pixel`] would ignore.
    fn kept(&self, rows: Range<u32>) -> Range<u32> {
        let start = rows.start.max(self.rows.start);
        start..rows.end.min(self.rows.end).max(start)
    }

    /// The pixels drawing may touch: the canvas's kept rows, narrowed to its
    /// clip and to `clip` when given. The result may be empty (`left >= right`).
    fn drawable(&self, clip: Option<PixelBounds>) -> PixelBounds {
        let mut area = PixelBounds {
            left: 0,
            top: self.rows.start,
            right: self.width,
            bottom: self.rows.end,
        };
        for bounds in [self.clip, clip].into_iter().flatten() {
            area.left = area.left.max(bounds.left);
            area.top = area.top.max(bounds.top);
            area.right = area.right.min(bounds.right);
            area.bottom = area.bottom.min(bounds.bottom);
        }
        area
    }

    /// Blends `rgba` over every pixel in `left..right` × `top..bottom`
    /// that the canvas clip allows, a row slice at a time.
    fn fill(&mut self, [left, top, right, bottom]: [u32; 4], rgba: [u8; 4]) {
        let area = self.drawable(None);
        let (left, right) = (left.max(area.left), right.min(area.right));
        let (top, bottom) = (top.max(area.top), bottom.min(area.bottom));
        if left >= right || top >= bottom {
            return;
        }
        let stride = self.width as usize * 4;
        for y in top..bottom {
            // `drawable` keeps `y` within the kept rows.
            let start = (y - self.rows.start) as usize * stride;
            let row = &mut self.pixels[start + left as usize * 4..start + right as usize * 4];
            if rgba[3] == 255 {
                for pixel in row.as_chunks_mut::<4>().0 {
                    *pixel = rgba;
                }
            } else {
                for pixel in row.as_chunks_mut::<4>().0 {
                    blend_pixel(pixel, rgba);
                }
            }
        }
    }

    /// Blends `mask`, its top-left pixel at device `origin`, in `rgba`
    /// scaled by each pixel's coverage, inside `clip` and the canvas clip.
    fn blend_mask(
        &mut self,
        mask: &GlyphMask,
        origin: (i64, i64),
        rgba: [u8; 4],
        clip: Option<PixelBounds>,
    ) {
        let area = self.drawable(clip);
        let span = |start: i64, length: usize, low: u32, high: u32| {
            let first = start.max(i64::from(low));
            let last = (start + length as i64).min(i64::from(high));
            (first < last).then(|| ((first - start) as usize, (last - start) as usize))
        };
        let (Some(columns), Some(rows)) = (
            span(origin.0, mask.width, area.left, area.right),
            span(origin.1, mask.height, area.top, area.bottom),
        ) else {
            return;
        };
        let stride = self.width as usize * 4;
        let opacity = f32::from(rgba[3]);
        // Both spans are inside the kept rows, so these offsets are too.
        let left = (origin.0 + columns.0 as i64) as usize * 4;
        let right = (origin.0 + columns.1 as i64) as usize * 4;
        for gy in rows.0..rows.1 {
            let row_start = gy * mask.width;
            let coverage = &mask.coverage[row_start + columns.0..row_start + columns.1];
            let canvas_row = (origin.1 + gy as i64 - i64::from(self.rows.start)) as usize * stride;
            let pixels = &mut self.pixels[canvas_row + left..canvas_row + right];
            for (pixel, &value) in pixels.as_chunks_mut::<4>().0.iter_mut().zip(coverage) {
                let alpha = (value * opacity).round() as u8;
                if alpha > 0 {
                    blend_pixel(pixel, [rgba[0], rgba[1], rgba[2], alpha]);
                }
            }
        }
    }

    fn into_frame(self) -> Frame {
        Frame {
            width: self.width,
            height: self.height,
            pixels: self.pixels,
        }
    }

    /// The straight-alpha pixel at `(x, y)`; the caller keeps it in bounds.
    /// Rows that are not kept read as transparent.
    fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        if !self.rows.contains(&y) {
            return [0; 4];
        }
        let offset = ((y - self.rows.start) as usize * self.width as usize + x as usize) * 4;
        let mut pixel = [0; 4];
        pixel.copy_from_slice(&self.pixels[offset..offset + 4]);
        pixel
    }

    /// Bilinearly samples the canvas at pixel coordinates `(x, y)`, where
    /// pixel `(i, j)`'s center is at `(i, j)`, blending in premultiplied
    /// alpha. Outside the canvas is transparent.
    fn sample(&self, x: f32, y: f32) -> [u8; 4] {
        let (x0, y0) = (x.floor(), y.floor());
        let (tx, ty) = (x - x0, y - y0);
        let mut sum = [0.0_f32; 4];
        for (dy, wy) in [(0.0, 1.0 - ty), (1.0, ty)] {
            for (dx, wx) in [(0.0, 1.0 - tx), (1.0, tx)] {
                let weight = wx * wy;
                let (px, py) = (x0 + dx, y0 + dy);
                if weight <= 0.0
                    || px < 0.0
                    || py < 0.0
                    || px >= self.width as f32
                    || py >= self.height as f32
                {
                    continue;
                }
                let pixel = self.pixel(px as u32, py as u32);
                let alpha = f32::from(pixel[3]) * weight;
                for channel in 0..3 {
                    sum[channel] += f32::from(pixel[channel]) * alpha;
                }
                sum[3] += alpha;
            }
        }
        if sum[3] <= 0.0 {
            return [0; 4];
        }
        let channel = |value: f32| (value / sum[3]).round().clamp(0.0, 255.0) as u8;
        [
            channel(sum[0]),
            channel(sum[1]),
            channel(sum[2]),
            sum[3].round().clamp(0.0, 255.0) as u8,
        ]
    }
}

/// The index of the [`paint::DisplayItem::EndLayer`] matching a
/// [`paint::DisplayItem::BeginLayer`] just before `items[start]`, or
/// `items.len()` when it is missing.
fn matching_end(items: &[paint::DisplayItem], start: usize) -> usize {
    let mut depth = 0_usize;
    for (index, item) in items.iter().enumerate().skip(start) {
        match item {
            paint::DisplayItem::BeginLayer { .. } => depth += 1,
            paint::DisplayItem::EndLayer if depth == 0 => return index,
            paint::DisplayItem::EndLayer => depth -= 1,
            _ => {}
        }
    }
    items.len()
}

/// The smallest rectangle containing both.
fn union(a: paint::Rect, b: paint::Rect) -> paint::Rect {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    paint::Rect {
        x,
        y,
        width: a.right().max(b.right()) - x,
        height: a.bottom().max(b.bottom()) - y,
    }
}

/// A generous bound, in CSS pixels, of what `items` can paint, nested
/// layers' transforms included; `None` when they paint nothing.
fn list_bounds(items: &[paint::DisplayItem]) -> Option<paint::Rect> {
    let mut bounds: Option<paint::Rect> = None;
    let mut index = 0;
    while index < items.len() {
        let item = match &items[index] {
            paint::DisplayItem::BeginLayer {
                transform, filter, ..
            } => {
                let end = matching_end(items, index + 1);
                let inner = list_bounds(&items[index + 1..end]);
                index = end;
                let reach: f32 = filter.iter().map(paint::FilterFunction::reach).sum();
                inner
                    .map(|rect| paint::Rect {
                        x: rect.x - reach,
                        y: rect.y - reach,
                        width: rect.width + 2.0 * reach,
                        height: rect.height + 2.0 * reach,
                    })
                    .map(|rect| transform.map_or(rect, |matrix| matrix.bounds(rect)))
            }
            paint::DisplayItem::EndLayer
            | paint::DisplayItem::Clip { .. }
            | paint::DisplayItem::LayerEffect(_) => None,
            paint::DisplayItem::BackdropBlur { rect, .. } => Some(*rect),
            paint::DisplayItem::FillRect { rect, .. }
            | paint::DisplayItem::FillRoundedRect { rect, .. }
            | paint::DisplayItem::LinearGradient { rect, .. }
            | paint::DisplayItem::BackgroundImage { rect, .. }
            | paint::DisplayItem::Image { rect, .. } => Some(*rect),
            paint::DisplayItem::BoxShadow { rect, blur, .. } => {
                let reach = 1.5 * blur.max(0.0) + 1.0;
                Some(paint::Rect {
                    x: rect.x - reach,
                    y: rect.y - reach,
                    width: rect.width + 2.0 * reach,
                    height: rect.height + 2.0 * reach,
                })
            }
            paint::DisplayItem::Text {
                x,
                baseline,
                font_size,
                text,
                ..
            } => {
                // Every glyph is assumed at most 1em wide, with an em of
                // margin each side for overhangs and synthetic styles.
                let size = font_size.max(0.0);
                Some(paint::Rect {
                    x: x - size,
                    y: baseline - 1.5 * size,
                    width: (text.chars().count() as f32 + 2.0) * size,
                    height: 2.5 * size,
                })
            }
            paint::DisplayItem::StrokeLine {
                from, to, width, ..
            } => {
                let half = width.max(0.0) / 2.0 + 1.0;
                Some(paint::Rect {
                    x: from.0.min(to.0) - half,
                    y: from.1.min(to.1) - half,
                    width: (from.0 - to.0).abs() + 2.0 * half,
                    height: (from.1 - to.1).abs() + 2.0 * half,
                })
            }
        };
        if let Some(item) = item {
            bounds = Some(bounds.map_or(item, |bounds| union(bounds, item)));
        }
        index += 1;
    }
    bounds
}

/// Whether something painted within `bounds` (a [`list_bounds`] result)
/// could touch `visible`. `bounds` is first grown by its own height and
/// width, and by a CSS pixel, on every side: the bounds of text assume
/// ordinary glyph proportions, and edges round to device pixels.
fn reaches(bounds: paint::Rect, visible: paint::Rect) -> bool {
    let (margin_x, margin_y) = (bounds.width.abs() + 1.0, bounds.height.abs() + 1.0);
    // Written so that a NaN coordinate counts as reaching.
    !(bounds.x - margin_x >= visible.right()
        || bounds.right() + margin_x <= visible.x
        || bounds.y - margin_y >= visible.bottom()
        || bounds.bottom() + margin_y <= visible.y)
}

/// Whether `items` can be drawn as separate horizontal strips. A backdrop
/// blur reads the pixels around its box, which another strip may hold.
fn strips_are_independent(items: &[paint::DisplayItem]) -> bool {
    !items
        .iter()
        .any(|item| matches!(item, paint::DisplayItem::BackdropBlur { .. }))
}

/// `item` moved by `(dx, dy)` CSS pixels.
fn translate_item(item: &paint::DisplayItem, dx: f32, dy: f32) -> paint::DisplayItem {
    let mut item = item.clone();
    match &mut item {
        paint::DisplayItem::FillRect { rect, .. }
        | paint::DisplayItem::FillRoundedRect { rect, .. }
        | paint::DisplayItem::BackdropBlur { rect, .. }
        | paint::DisplayItem::BoxShadow { rect, .. }
        | paint::DisplayItem::Image { rect, .. } => *rect = rect.translate(dx, dy),
        paint::DisplayItem::LinearGradient { rect, tile, .. }
        | paint::DisplayItem::BackgroundImage { rect, tile, .. } => {
            *rect = rect.translate(dx, dy);
            *tile = tile.translate(dx, dy);
        }
        paint::DisplayItem::Text {
            x, baseline, clip, ..
        } => {
            *x += dx;
            *baseline += dy;
            *clip = clip.map(|clip| clip.translate(dx, dy));
        }
        paint::DisplayItem::StrokeLine { from, to, .. } => {
            *from = (from.0 + dx, from.1 + dy);
            *to = (to.0 + dx, to.1 + dy);
        }
        paint::DisplayItem::Clip { rect } => *rect = rect.map(|rect| rect.translate(dx, dy)),
        paint::DisplayItem::BeginLayer { transform, .. } => {
            *transform = transform.map(|matrix| {
                paint::Affine::translate(dx, dy)
                    .then_after(matrix)
                    .then_after(paint::Affine::translate(-dx, -dy))
            });
        }
        paint::DisplayItem::EndLayer => {}
        paint::DisplayItem::LayerEffect(effect) => match effect {
            paint::LayerEffect::Shape(shape) => *shape = translate_shape(shape, dx, dy),
            paint::LayerEffect::Mask(layers) => {
                for layer in layers {
                    layer.items = layer
                        .items
                        .iter()
                        .map(|item| translate_item(item, dx, dy))
                        .collect();
                }
            }
        },
    }
    item
}

/// `shape` moved by `(dx, dy)` CSS pixels.
fn translate_shape(shape: &paint::ClipShape, dx: f32, dy: f32) -> paint::ClipShape {
    match shape {
        paint::ClipShape::Rect(rect) => paint::ClipShape::Rect(rect.translate(dx, dy)),
        paint::ClipShape::RoundedRect { rect, radii } => paint::ClipShape::RoundedRect {
            rect: rect.translate(dx, dy),
            radii: *radii,
        },
        paint::ClipShape::Ellipse(rect) => paint::ClipShape::Ellipse(rect.translate(dx, dy)),
        paint::ClipShape::Polygon { points, even_odd } => paint::ClipShape::Polygon {
            points: points.iter().map(|(x, y)| (x + dx, y + dy)).collect(),
            even_odd: *even_odd,
        },
    }
}

/// A clip rectangle in device pixels: a pixel `(x, y)` may be drawn when
/// `left <= x < right` and `top <= y < bottom`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PixelBounds {
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
}

impl PixelBounds {
    /// Whether text clipped to `bounds` (if any) may draw pixel `(x, y)`.
    fn allows(bounds: Option<Self>, x: u32, y: u32) -> bool {
        bounds.is_none_or(|bounds| {
            (bounds.left..bounds.right).contains(&x) && (bounds.top..bounds.bottom).contains(&y)
        })
    }
}

/// A software compositor for a fixed device-pixel viewport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compositor {
    width: u32,
    height: u32,
}

impl Compositor {
    /// Opaque white used to clear a new frame.
    pub const CLEAR_COLOR: [u8; 4] = [255, 255, 255, 255];

    /// Creates a compositor with a device-pixel viewport.
    pub fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }

    /// Rasterizes paint commands into a new RGBA8 frame.
    pub fn compose(&self, items: &[DisplayItem]) -> Frame {
        log::debug!(
            "compositing frame {}x{} from {} items",
            self.width,
            self.height,
            items.len()
        );
        if self.width == 0 || self.height == 0 {
            log::debug!(
                "compositing into a zero-size surface ({}x{})",
                self.width,
                self.height
            );
        }
        let mut frame = Canvas::new(self.width, self.height, Self::CLEAR_COLOR, (0, 0));
        for item in items {
            match item {
                DisplayItem::FillRect {
                    x,
                    y,
                    width,
                    height,
                    rgba,
                } => {
                    log::trace!("fill rect {width}x{height} at ({x}, {y}) rgba {rgba:?}");
                    frame.fill(
                        [*x, *y, x.saturating_add(*width), y.saturating_add(*height)],
                        *rgba,
                    );
                }
                DisplayItem::FillRoundedRect {
                    left,
                    top,
                    right,
                    bottom,
                    radii,
                    rgba,
                } => self.fill_rounded_rect(
                    &mut frame,
                    [*left, *top, *right, *bottom],
                    *radii,
                    |_, _| *rgba,
                ),
                DisplayItem::Text {
                    x,
                    baseline,
                    font_size,
                    text,
                    rgba,
                } => self.draw_text(
                    &mut frame,
                    *x,
                    *baseline,
                    *font_size,
                    0.0,
                    text,
                    *rgba,
                    None,
                    (false, false),
                ),
                DisplayItem::StrokeLine {
                    from,
                    to,
                    width,
                    rgba,
                } => self.stroke_line(&mut frame, *from, *to, *width, *rgba),
                DisplayItem::BoxShadow {
                    left,
                    top,
                    right,
                    bottom,
                    radii,
                    sigma,
                    rgba,
                } => self.fill_box_shadow(
                    &mut frame,
                    [*left, *top, *right, *bottom],
                    *radii,
                    *sigma,
                    *rgba,
                ),
            }
        }
        frame.into_frame()
    }

    /// Fills the rounded rectangle `[left, top, right, bottom]` (device
    /// pixels) blurred by a Gaussian with standard deviation `sigma`.
    ///
    /// Each pixel's coverage comes from its center's signed distance `d` to
    /// the shape: `0.5 * erfc(d / (sigma * sqrt 2))`, the exact result for a
    /// straight edge and a close approximation near corners. With `sigma`
    /// 0, edges are anti-aliased over one pixel.
    fn fill_box_shadow(
        &self,
        frame: &mut Canvas,
        [left, top, right, bottom]: [f32; 4],
        radii: [[f32; 2]; 4],
        sigma: f32,
        rgba: [u8; 4],
    ) {
        log::trace!("box shadow ({left}, {top})-({right}, {bottom}) radii {radii:?} sigma {sigma}");
        if right <= left || bottom <= top || rgba[3] == 0 {
            return;
        }
        let reach = 3.0 * sigma + 1.0;
        let first =
            |value: f32, limit: u32| (value - reach).floor().clamp(0.0, limit as f32) as u32;
        let last = |value: f32, limit: u32| (value + reach).ceil().clamp(0.0, limit as f32) as u32;
        let (x_start, x_end) = (first(left, frame.width), last(right, frame.width));
        let Range {
            start: y_start,
            end: y_end,
        } = frame.kept(first(top, frame.height)..last(bottom, frame.height));
        let [tl, tr, br, bl] = radii;
        // Each corner as (center x, center y, radius x, radius y, which
        // side of the center the curve is on).
        let corners = [
            (left + tl[0], top + tl[1], tl, -1.0, -1.0),
            (right - tr[0], top + tr[1], tr, 1.0, -1.0),
            (right - br[0], bottom - br[1], br, 1.0, 1.0),
            (left + bl[0], bottom - bl[1], bl, -1.0, 1.0),
        ];
        let (center_x, center_y) = ((left + right) / 2.0, (top + bottom) / 2.0);
        let (half_width, half_height) = ((right - left) / 2.0, (bottom - top) / 2.0);
        let distance = |x: f32, y: f32| {
            for &(cx, cy, [rx, ry], sx, sy) in &corners {
                let (dx, dy) = ((x - cx) * sx, (y - cy) * sy);
                if rx > 0.0 && ry > 0.0 && dx > 0.0 && dy > 0.0 {
                    // Approximate distance to the ellipse, exact for circles.
                    let normalized = ((dx / rx).powi(2) + (dy / ry).powi(2)).sqrt();
                    return (normalized - 1.0) * rx.min(ry);
                }
            }
            let qx = (x - center_x).abs() - half_width;
            let qy = (y - center_y).abs() - half_height;
            let outside = qx.max(0.0).hypot(qy.max(0.0));
            outside + qx.max(qy).min(0.0)
        };
        for py in y_start..y_end {
            for px in x_start..x_end {
                let d = distance(px as f32 + 0.5, py as f32 + 0.5);
                let coverage = if sigma > 0.0 {
                    0.5 * erfc(d / (sigma * std::f32::consts::SQRT_2))
                } else {
                    (0.5 - d).clamp(0.0, 1.0)
                };
                let alpha = (f32::from(rgba[3]) * coverage).round() as u8;
                if alpha > 0 {
                    self.put_pixel(frame, px, py, [rgba[0], rgba[1], rgba[2], alpha]);
                }
            }
        }
    }

    /// Fills the rectangle `[left, top, right, bottom]` (device pixels) with
    /// elliptical corners, coloring each pixel with `color_at`. Pixels on a
    /// curve are blended by the fraction of a 4x4 grid of samples that falls
    /// inside the shape.
    fn fill_rounded_rect(
        &self,
        frame: &mut Canvas,
        [left, top, right, bottom]: [f32; 4],
        radii: [[f32; 2]; 4],
        color_at: impl Fn(u32, u32) -> [u8; 4],
    ) {
        log::trace!("fill rounded rect ({left}, {top})-({right}, {bottom}) radii {radii:?}");
        if right <= left || bottom <= top {
            return;
        }
        // Each corner as (center x, center y, radius x, radius y, which
        // side of the center the curve is on).
        let [tl, tr, br, bl] = radii;
        let corners = [
            (left + tl[0], top + tl[1], tl, -1.0, -1.0),
            (right - tr[0], top + tr[1], tr, 1.0, -1.0),
            (right - br[0], bottom - br[1], br, 1.0, 1.0),
            (left + bl[0], bottom - bl[1], bl, -1.0, 1.0),
        ];
        let inside = |x: f32, y: f32| {
            corners.iter().all(|&(cx, cy, [rx, ry], sx, sy)| {
                let (dx, dy) = ((x - cx) * sx, (y - cy) * sy);
                if rx <= 0.0 || ry <= 0.0 || dx <= 0.0 || dy <= 0.0 {
                    return true;
                }
                (dx / rx).powi(2) + (dy / ry).powi(2) <= 1.0
            })
        };
        let in_corner = |px: f32, py: f32| {
            corners.iter().any(|&(cx, cy, [rx, ry], sx, sy)| {
                rx > 0.0
                    && ry > 0.0
                    && (if sx < 0.0 { px < cx } else { px + 1.0 > cx })
                    && (if sy < 0.0 { py < cy } else { py + 1.0 > cy })
            })
        };
        let range = |start: f32, end: f32, limit: u32| {
            start.floor().clamp(0.0, limit as f32) as u32
                ..end.ceil().clamp(0.0, limit as f32) as u32
        };
        const SAMPLES: u32 = 4;
        for py in frame.kept(range(top, bottom, frame.height)) {
            for px in range(left, right, frame.width) {
                let (x, y) = (px as f32, py as f32);
                let coverage = if in_corner(x, y) {
                    let mut hits = 0;
                    for sy in 0..SAMPLES {
                        for sx in 0..SAMPLES {
                            let sample_x = x + (sx as f32 + 0.5) / SAMPLES as f32;
                            let sample_y = y + (sy as f32 + 0.5) / SAMPLES as f32;
                            if (left..right).contains(&sample_x)
                                && (top..bottom).contains(&sample_y)
                                && inside(sample_x, sample_y)
                            {
                                hits += 1;
                            }
                        }
                    }
                    hits as f32 / (SAMPLES * SAMPLES) as f32
                } else {
                    let center = (x + 0.5, y + 0.5);
                    if (left..right).contains(&center.0) && (top..bottom).contains(&center.1) {
                        1.0
                    } else {
                        0.0
                    }
                };
                let rgba = color_at(px, py);
                let alpha = (coverage * f32::from(rgba[3])).round() as u8;
                if alpha > 0 {
                    self.put_pixel(frame, px, py, [rgba[0], rgba[1], rgba[2], alpha]);
                }
            }
        }
    }

    /// Converts a paint rounded rectangle to a device-pixel
    /// [`DisplayItem::FillRoundedRect`] at `scale` device pixels per CSS
    /// pixel. Edges snap to device pixel boundaries like
    /// [`DisplayItem::FillRect`] edges; radii shrink again if snapping made
    /// the rectangle too small for them.
    fn rounded_rect_item(
        rect: &paint::Rect,
        radii: &paint::CornerRadii,
        color: &paint::Color,
        scale: f32,
    ) -> DisplayItem {
        let edge = |value: f32| (value * scale).round();
        let (left, top, right, bottom) = (
            edge(rect.x),
            edge(rect.y),
            edge(rect.right()),
            edge(rect.bottom()),
        );
        DisplayItem::FillRoundedRect {
            left,
            top,
            right,
            bottom,
            radii: Self::device_radii(radii, scale, right - left, bottom - top),
            rgba: [color.r, color.g, color.b, color.a],
        }
    }

    /// `radii` in device pixels at `scale`, as `[horizontal, vertical]` per
    /// corner, shrunk by a common factor if needed to fit a `width` by
    /// `height` device-pixel rectangle.
    fn device_radii(
        radii: &paint::CornerRadii,
        scale: f32,
        width: f32,
        height: f32,
    ) -> [[f32; 2]; 4] {
        let mut radii = radii
            .scaled(scale)
            .into_array()
            .map(|radius| [radius.horizontal, radius.vertical]);
        let (width, height) = (width.max(0.0), height.max(0.0));
        let fit = |length: f32, a: f32, b: f32| {
            if a + b > length {
                length / (a + b)
            } else {
                1.0
            }
        };
        let factor = fit(width, radii[0][0], radii[1][0])
            .min(fit(width, radii[3][0], radii[2][0]))
            .min(fit(height, radii[0][1], radii[3][1]))
            .min(fit(height, radii[1][1], radii[2][1]));
        for radius in radii.iter_mut().flatten() {
            *radius *= factor;
        }
        radii
    }

    /// Converts a paint box shadow to a device-pixel
    /// [`DisplayItem::BoxShadow`] at `scale` device pixels per CSS pixel.
    /// Edges are not snapped, since the blur softens them anyway.
    fn box_shadow_item(
        rect: &paint::Rect,
        radii: &paint::CornerRadii,
        blur: f32,
        color: &paint::Color,
        scale: f32,
    ) -> DisplayItem {
        let (left, top) = (rect.x * scale, rect.y * scale);
        let (right, bottom) = (rect.right() * scale, rect.bottom() * scale);
        DisplayItem::BoxShadow {
            left,
            top,
            right,
            bottom,
            radii: Self::device_radii(radii, scale, right - left, bottom - top),
            sigma: blur.max(0.0) * scale / 2.0,
            rgba: [color.r, color.g, color.b, color.a],
        }
    }

    /// Draws text by sampling each scaled glyph bitmap at device-pixel
    /// centers (nearest-neighbor scaling). `(bold, italic)` request
    /// synthetic styles: bold thickens strokes by one glyph pixel to the
    /// right, and italic slants rows by [`SYNTHETIC_SLANT`] about the
    /// baseline.
    #[allow(clippy::too_many_arguments)]
    fn draw_text(
        &self,
        frame: &mut Canvas,
        x: f32,
        baseline: f32,
        font_size: f32,
        letter_spacing: f32,
        text: &str,
        rgba: [u8; 4],
        clip: Option<PixelBounds>,
        (bold, italic): (bool, bool),
    ) {
        let scale = BitmapFont::scale(font_size);
        if scale <= 0.0 {
            log::trace!("skipping text at non-positive font size {font_size}");
            return;
        }
        log::trace!(
            "draw bitmap text {} chars at ({x}, {baseline}) size {font_size}",
            text.chars().count()
        );
        let top = baseline - BitmapFont::GLYPH_HEIGHT as f32 * scale;
        let rows = top.floor().max(0.0) as u32..baseline.ceil().max(0.0) as u32;
        let thicken = if bold { scale } else { 0.0 };
        let shift = |py: u32| {
            if italic {
                SYNTHETIC_SLANT * (baseline - (py as f32 + 0.5))
            } else {
                0.0
            }
        };
        let max_shift = if italic {
            SYNTHETIC_SLANT * (baseline - top)
        } else {
            0.0
        };
        let mut cell_x = x;
        for character in text.chars() {
            if let Some(glyph) = glyph(character) {
                let right = cell_x + BitmapFont::GLYPH_WIDTH as f32 * scale + thicken + max_shift;
                let columns = cell_x.floor().max(0.0) as u32..right.ceil().max(0.0) as u32;
                for py in rows.clone() {
                    let row = ((py as f32 + 0.5 - top) / scale).floor();
                    if !(0.0..BitmapFont::GLYPH_HEIGHT as f32).contains(&row) {
                        continue;
                    }
                    let bits = glyph[row as usize];
                    // Whether the glyph covers horizontal position `sample`.
                    let lit = |sample: f32| {
                        let column = ((sample - cell_x) / scale).floor();
                        (0.0..BitmapFont::GLYPH_WIDTH as f32).contains(&column)
                            && bits & (1 << (BitmapFont::GLYPH_WIDTH - 1 - column as u32)) != 0
                    };
                    let row_shift = shift(py);
                    for px in columns.clone() {
                        let sample = px as f32 + 0.5 - row_shift;
                        if (lit(sample) || (bold && lit(sample - thicken)))
                            && PixelBounds::allows(clip, px, py)
                        {
                            self.put_pixel(frame, px, py, rgba);
                        }
                    }
                }
            } else {
                log::trace!("no bitmap glyph for {character:?}; leaving a blank cell");
            }
            cell_x += BitmapFont::ADVANCE * scale + letter_spacing;
        }
    }

    fn put_pixel(&self, frame: &mut Canvas, x: u32, y: u32, rgba: [u8; 4]) {
        if x >= frame.width || !frame.rows.contains(&y) || !PixelBounds::allows(frame.clip, x, y) {
            return;
        }
        let offset = (((y - frame.rows.start) * frame.width + x) * 4) as usize;
        blend_pixel(
            &mut frame.pixels[offset..offset + 4].as_chunks_mut::<4>().0[0],
            rgba,
        );
    }

    /// Rasterizes a paint crate display list into a new frame.
    ///
    /// One CSS pixel maps to one device pixel. Rectangle edges are rounded to
    /// the nearest pixel boundary, so a rectangle covers the pixels whose
    /// centers it contains, and parts outside the frame are clipped. Text is
    /// drawn with the built-in [`BitmapFont`]; [`paint::DisplayItem::Image`]
    /// items are skipped (use [`Compositor::compose_page`]). Clips and
    /// layers are honored as in [`Compositor::compose_page`].
    pub fn compose_paint(&self, list: &paint::DisplayList) -> Frame {
        log::debug!(
            "compositing paint display list with {} items",
            list.items.len()
        );
        self.compose_scaled(list, FontChoice::Bitmap, None, 1.0)
    }

    /// Rasterizes a paint crate display list into a new frame, drawing text
    /// with `font` and anti-aliasing glyph edges.
    ///
    /// `scale` is device pixels per CSS pixel (for example 2.0 on a Retina
    /// display); this compositor's viewport is in device pixels. Text is
    /// rasterized at device resolution, so it stays sharp at any scale.
    /// Lay the document out with the same `font` so text runs fit the
    /// widths layout measured. Rectangle edges round to the nearest device
    /// pixel boundary, and parts outside the frame are clipped.
    ///
    /// Every text run uses `font`, whatever its [`paint::FontId`].
    /// [`paint::DisplayItem::Image`] items are skipped; use
    /// [`Self::compose_page`] to draw them.
    pub fn compose_paint_with_font(
        &self,
        list: &paint::DisplayList,
        font: &OutlineFont,
        scale: f32,
    ) -> Frame {
        self.compose_scaled(list, FontChoice::Single(font), None, scale)
    }

    /// Rasterizes a paint crate display list into a new frame, drawing
    /// pictures from `images` and each text run with the face `fonts` has
    /// for its [`paint::FontId`].
    ///
    /// This is [`Self::compose_paint_with_font`] plus images and web fonts.
    /// Lay the document out with the same `fonts` so each run uses the face
    /// layout measured. Runs whose face is the [`BitmapFont`] fallback (no
    /// default outline font) are drawn with it, scaled to device pixels.
    ///
    /// Each [`paint::DisplayItem::Image`] is stretched to fill its rectangle,
    /// whose edges snap to device pixel boundaries like rectangle fills. The
    /// picture is resampled (bitmaps) or rasterized (SVG) at that device size
    /// and blended over what is already drawn. Images missing from `images`
    /// draw nothing.
    ///
    /// A frame at least 512 device pixels tall is cut into horizontal strips
    /// that are drawn at the same time on the browser's worker threads
    /// ([`common::parallel`]). The pixels are the same as when the frame is
    /// drawn on one thread, whatever the number of workers. A list with a
    /// [`paint::DisplayItem::BackdropBlur`] is drawn on the calling thread,
    /// because a blur reads pixels its strip might not hold.
    pub fn compose_page(
        &self,
        list: &paint::DisplayList,
        fonts: &FontCollection,
        images: &ImageStore,
        scale: f32,
    ) -> Frame {
        self.compose_scaled(list, FontChoice::Collection(fonts), Some(images), scale)
    }

    fn compose_scaled(
        &self,
        list: &paint::DisplayList,
        fonts: FontChoice<'_>,
        images: Option<&ImageStore>,
        scale: f32,
    ) -> Frame {
        log::debug!(
            "compositing frame {}x{} from {} items at scale {scale}",
            self.width,
            self.height,
            list.items.len()
        );
        if self.width == 0 || self.height == 0 {
            log::debug!(
                "compositing into a zero-size surface ({}x{})",
                self.width,
                self.height
            );
        }
        if self.height < 2 * STRIP_ROWS || !strips_are_independent(&list.items) {
            return self.compose_whole(list, fonts, images, scale);
        }
        // Tall frames are cut into horizontal strips drawn on the browser's
        // worker threads. Each strip is a canvas of the whole frame that
        // only keeps its own rows, so every coordinate is computed exactly
        // as when the frame is drawn whole and the pixels are identical.
        let tops: Vec<u32> = (0..self.height).step_by(STRIP_ROWS as usize).collect();
        let strips = common::parallel::map(&tops, |&top| {
            let rows = top..(top + STRIP_ROWS).min(self.height);
            let mut canvas =
                Canvas::window(self.width, self.height, rows, Self::CLEAR_COLOR, (0, 0));
            canvas.cull = true;
            self.draw_items(&mut canvas, &list.items, fonts, images, scale);
            canvas.pixels
        });
        let mut pixels = Vec::with_capacity(self.width as usize * self.height as usize * 4);
        for strip in &strips {
            pixels.extend_from_slice(strip);
        }
        Frame {
            width: self.width,
            height: self.height,
            pixels,
        }
    }

    /// Draws the whole frame on one canvas, on the calling thread.
    fn compose_whole(
        &self,
        list: &paint::DisplayList,
        fonts: FontChoice<'_>,
        images: Option<&ImageStore>,
        scale: f32,
    ) -> Frame {
        let mut canvas = Canvas::new(self.width, self.height, Self::CLEAR_COLOR, (0, 0));
        self.draw_items(&mut canvas, &list.items, fonts, images, scale);
        canvas.into_frame()
    }

    /// Draws `items` onto `canvas` at `scale` device pixels per CSS pixel,
    /// handling clips and layers.
    fn draw_items(
        &self,
        canvas: &mut Canvas,
        items: &[paint::DisplayItem],
        fonts: FontChoice<'_>,
        images: Option<&ImageStore>,
        scale: f32,
    ) {
        // Items are in CSS pixels relative to the viewport; a layer canvas
        // starts at `origin` device pixels, so its items move back by that.
        let (dx, dy) = (
            -(canvas.origin.0 as f32) / scale,
            -(canvas.origin.1 as f32) / scale,
        );
        // The canvas in CSS pixels in the items' coordinates, for culling.
        let visible = canvas.cull.then(|| paint::Rect {
            x: canvas.origin.0 as f32 / scale,
            y: (i64::from(canvas.origin.1) + i64::from(canvas.rows.start)) as f32 / scale,
            width: canvas.width as f32 / scale,
            height: canvas.rows.len() as f32 / scale,
        });
        let mut index = 0;
        while index < items.len() {
            let item = &items[index];
            index += 1;
            if let Some(visible) = visible {
                let end = match item {
                    paint::DisplayItem::BeginLayer { .. } => matching_end(items, index),
                    _ => index - 1,
                };
                let painted = &items[index - 1..(end + 1).min(items.len())];
                if !matches!(
                    item,
                    paint::DisplayItem::Clip { .. } | paint::DisplayItem::EndLayer
                ) && !list_bounds(painted).is_some_and(|bounds| reaches(bounds, visible))
                {
                    index = (end + 1).min(items.len());
                    continue;
                }
            }
            match item {
                paint::DisplayItem::BeginLayer {
                    opacity,
                    filter,
                    transform,
                } => {
                    let end = matching_end(items, index);
                    self.draw_layer(
                        canvas,
                        &items[index..end],
                        (*opacity, filter),
                        *transform,
                        fonts,
                        images,
                        scale,
                    );
                    index = end + 1;
                }
                paint::DisplayItem::EndLayer => log::debug!("ignoring unmatched end of layer"),
                paint::DisplayItem::Clip { rect } => {
                    canvas.clip = rect.map(|rect| {
                        let rect = rect.translate(dx, dy);
                        let edge = |value: f32, limit: u32| {
                            (value * scale).round().clamp(0.0, limit as f32) as u32
                        };
                        PixelBounds {
                            left: edge(rect.x, canvas.width),
                            top: edge(rect.y, canvas.height),
                            right: edge(rect.right(), canvas.width),
                            bottom: edge(rect.bottom(), canvas.height),
                        }
                    });
                }
                paint::DisplayItem::BackdropBlur { rect, blur } => {
                    let rect = rect.translate(dx, dy);
                    self.blur_backdrop(canvas, rect, *blur * scale, scale);
                }
                _ if dx == 0.0 && dy == 0.0 => self.draw_item(canvas, item, fonts, images, scale),
                _ => self.draw_item(canvas, &translate_item(item, dx, dy), fonts, images, scale),
            }
        }
    }

    /// Applies a bounded square-kernel approximation of `backdrop-filter: blur()`
    /// to the existing pixels inside `rect`. The sample radius is capped at 24
    /// device pixels. The clipped region is replaced with averages from the
    /// unchanged backdrop, so siblings behind the box contribute to the effect.
    fn blur_backdrop(&self, canvas: &mut Canvas, rect: paint::Rect, blur: f32, scale: f32) {
        let edge = |value: f32, limit: u32| (value * scale).round().clamp(0.0, limit as f32) as u32;
        let left = edge(rect.x, canvas.width);
        let top = edge(rect.y, canvas.height);
        let right = edge(rect.right(), canvas.width);
        let bottom = edge(rect.bottom(), canvas.height);
        if right <= left || bottom <= top {
            return;
        }
        let radius = (blur.max(0.0) * scale * 0.5).ceil().clamp(0.0, 24.0) as i32;
        if radius == 0 {
            return;
        }
        debug_assert_eq!(canvas.rows, 0..canvas.height, "blur needs every row");
        let source = canvas.pixels.clone();
        let bounds = canvas.clip.unwrap_or(PixelBounds {
            left: 0,
            top: 0,
            right: canvas.width,
            bottom: canvas.height,
        });
        let (left, top, right, bottom) = (
            left.max(bounds.left),
            top.max(bounds.top),
            right.min(bounds.right),
            bottom.min(bounds.bottom),
        );
        for y in top..bottom {
            for x in left..right {
                let mut sums = [0u64; 4];
                let mut count = 0u64;
                for sy in
                    (y as i32 - radius).max(0)..=(y as i32 + radius).min(canvas.height as i32 - 1)
                {
                    for sx in (x as i32 - radius).max(0)
                        ..=(x as i32 + radius).min(canvas.width as i32 - 1)
                    {
                        if !PixelBounds::allows(canvas.clip, sx as u32, sy as u32) {
                            continue;
                        }
                        let offset = (sy as usize * canvas.width as usize + sx as usize) * 4;
                        for channel in 0..4 {
                            sums[channel] += u64::from(source[offset + channel]);
                        }
                        count += 1;
                    }
                }
                let offset = (y as usize * canvas.width as usize + x as usize) * 4;
                for (channel, sum) in sums.into_iter().enumerate() {
                    if let Some(average) = sum.checked_div(count) {
                        canvas.pixels[offset + channel] = average as u8;
                    }
                }
            }
        }
    }

    /// Draws a group: `items` onto a transparent surface, then that surface
    /// through `transform` (CSS pixels) at `opacity` onto `canvas`, within
    /// the canvas's clip.
    #[allow(clippy::too_many_arguments)]
    fn draw_layer(
        &self,
        canvas: &mut Canvas,
        items: &[paint::DisplayItem],
        (opacity, filter): (f32, &[paint::FilterFunction]),
        transform: Option<paint::Affine>,
        fonts: FontChoice<'_>,
        images: Option<&ImageStore>,
        scale: f32,
    ) {
        let opacity = if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
        } else {
            1.0
        };
        // Effects come first in the group and apply to the finished surface.
        let leading = items
            .iter()
            .take_while(|item| matches!(item, paint::DisplayItem::LayerEffect(_)))
            .count();
        let (effects, items) = items.split_at(leading);
        if opacity <= 0.0 || items.is_empty() {
            return;
        }
        // The canvas pixels the group may change.
        let dest = canvas.clip.unwrap_or(PixelBounds {
            left: 0,
            top: 0,
            right: canvas.width,
            bottom: canvas.height,
        });
        if dest.right <= dest.left || dest.bottom <= dest.top {
            return;
        }
        let (origin_x, origin_y) = canvas.origin;
        let fade = |pixel: [u8; 4]| {
            let alpha = (f32::from(pixel[3]) * opacity).round() as u8;
            [pixel[0], pixel[1], pixel[2], alpha]
        };
        let Some(matrix) = transform.filter(|matrix| !matrix.is_identity()) else {
            log::trace!("layer at opacity {opacity}");
            // The layer keeps only the rows the canvas keeps, except that
            // filters (blur) need every row.
            let kept = if filter.is_empty() {
                canvas.kept(dest.top..dest.bottom)
            } else {
                dest.top..dest.bottom
            };
            let mut layer = Canvas::window(
                dest.right - dest.left,
                dest.bottom - dest.top,
                kept.start - dest.top..kept.end - dest.top,
                [0; 4],
                (origin_x + dest.left as i32, origin_y + dest.top as i32),
            );
            layer.cull = canvas.cull;
            self.draw_items(&mut layer, items, fonts, images, scale);
            if !filter.is_empty() {
                let (w, h) = (layer.width as usize, layer.height as usize);
                crate::filter::apply(&mut layer.pixels, w, h, filter, scale);
            }
            self.apply_effects(&mut layer, effects, fonts, images, scale);
            for y in canvas.kept(layer.rows.start + dest.top..layer.rows.end + dest.top) {
                let y = y - dest.top;
                for x in 0..layer.width {
                    let pixel = fade(layer.pixel(x, y));
                    if pixel[3] > 0 {
                        self.put_pixel(canvas, x + dest.left, y + dest.top, pixel);
                    }
                }
            }
            return;
        };
        // The matrix in device pixels: the linear part is unchanged and
        // the translation scales.
        let device = paint::Affine {
            e: matrix.e * scale,
            f: matrix.f * scale,
            ..matrix
        };
        let Some(inverse) = device.inverse() else {
            log::trace!("singular layer transform {matrix:?}; nothing drawn");
            return;
        };
        let dest_device = paint::Rect {
            x: (origin_x + dest.left as i32) as f32,
            y: (origin_y + dest.top as i32) as f32,
            width: (dest.right - dest.left) as f32,
            height: (dest.bottom - dest.top) as f32,
        };
        // Draw only the content that can land on the destination.
        let mut source = inverse.bounds(dest_device);
        match list_bounds(items) {
            Some(content) => {
                let content = paint::Rect {
                    x: content.x * scale,
                    y: content.y * scale,
                    width: content.width * scale,
                    height: content.height * scale,
                };
                let (x, y) = (source.x.max(content.x), source.y.max(content.y));
                source = paint::Rect {
                    x,
                    y,
                    width: source.right().min(content.right()) - x,
                    height: source.bottom().min(content.bottom()) - y,
                };
            }
            None => return,
        }
        if !(source.width > 0.0 && source.height > 0.0) {
            return;
        }
        // One pixel of margin keeps bilinear samples at the edges exact;
        // filters that spread pixels need room to do so.
        let spread = filter.iter().map(paint::FilterFunction::reach).sum::<f32>() * scale;
        let margin = 1 + spread.ceil() as i64;
        let left = source.x.floor() as i64 - margin;
        let top = source.y.floor() as i64 - margin;
        let width = (source.right().ceil() as i64 + margin - left).max(0) as u64;
        let height = (source.bottom().ceil() as i64 + margin - top).max(0) as u64;
        if width * height > MAX_LAYER_PIXELS {
            log::debug!("transformed layer of {width}x{height} pixels is too large; skipped");
            return;
        }
        log::trace!(
            "layer at opacity {opacity} through {matrix:?}, {width}x{height} at ({left}, {top})"
        );
        let mut layer = Canvas::new(
            width as u32,
            height as u32,
            [0; 4],
            (left as i32, top as i32),
        );
        self.draw_items(&mut layer, items, fonts, images, scale);
        if !filter.is_empty() {
            crate::filter::apply(
                &mut layer.pixels,
                width as usize,
                height as usize,
                filter,
                scale,
            );
        }
        self.apply_effects(&mut layer, effects, fonts, images, scale);
        let covered = device.bounds(paint::Rect {
            x: left as f32,
            y: top as f32,
            width: width as f32,
            height: height as f32,
        });
        let span = |low: f32, high: f32, origin: i32, min: u32, max: u32| {
            let low =
                (low.floor() as i64 - i64::from(origin)).clamp(i64::from(min), i64::from(max));
            let high =
                (high.ceil() as i64 - i64::from(origin)).clamp(i64::from(min), i64::from(max));
            low as u32..high as u32
        };
        let rows = canvas.kept(span(
            covered.y,
            covered.bottom(),
            origin_y,
            dest.top,
            dest.bottom,
        ));
        let columns = span(covered.x, covered.right(), origin_x, dest.left, dest.right);
        for py in rows {
            for px in columns.clone() {
                let (sx, sy) = inverse.apply(
                    (i64::from(origin_x) + i64::from(px)) as f32 + 0.5,
                    (i64::from(origin_y) + i64::from(py)) as f32 + 0.5,
                );
                let pixel = fade(layer.sample(sx - left as f32 - 0.5, sy - top as f32 - 0.5));
                if pixel[3] > 0 {
                    self.put_pixel(canvas, px, py, pixel);
                }
            }
        }
    }

    /// Applies a group's [`paint::LayerEffect`]s to its finished surface:
    /// every pixel's alpha is multiplied by the clip shapes' antialiased
    /// coverage and by the combined coverage of the mask layers.
    fn apply_effects(
        &self,
        layer: &mut Canvas,
        effects: &[paint::DisplayItem],
        fonts: FontChoice<'_>,
        images: Option<&ImageStore>,
        scale: f32,
    ) {
        if effects.is_empty() || layer.rows.is_empty() {
            return;
        }
        let width = layer.width as usize;
        let mut coverage = vec![1.0_f32; width * layer.rows.len()];
        for effect in effects {
            let paint::DisplayItem::LayerEffect(effect) = effect else {
                continue;
            };
            match effect {
                paint::LayerEffect::Shape(shape) => {
                    let shape = DeviceShape::new(shape, scale, layer.origin);
                    shape.multiply(&mut coverage, layer.width, layer.rows.start);
                }
                paint::LayerEffect::Mask(mask_layers) => {
                    // Layers are listed topmost first; combine from the bottom.
                    let mut combined: Option<Vec<f32>> = None;
                    for mask in mask_layers.iter().rev() {
                        let mut surface = Canvas::window(
                            layer.width,
                            layer.height,
                            layer.rows.clone(),
                            [0; 4],
                            layer.origin,
                        );
                        surface.cull = layer.cull;
                        self.draw_items(&mut surface, &mask.items, fonts, images, scale);
                        let alphas = surface
                            .pixels
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .map(|pixel| f32::from(pixel[3]) / 255.0);
                        combined = Some(match combined {
                            None => alphas.collect(),
                            Some(below) => alphas
                                .zip(below)
                                .map(|(source, below)| {
                                    composite_mask(mask.composite, source, below)
                                })
                                .collect(),
                        });
                    }
                    if let Some(combined) = combined {
                        for (value, mask) in coverage.iter_mut().zip(combined) {
                            *value *= mask;
                        }
                    }
                }
            }
        }
        for (pixel, value) in layer.pixels.as_chunks_mut::<4>().0.iter_mut().zip(coverage) {
            if value < 1.0 {
                pixel[3] = (f32::from(pixel[3]) * value.clamp(0.0, 1.0)).round() as u8;
            }
        }
    }

    /// Draws one item other than a clip or layer marker onto `frame`.
    fn draw_item(
        &self,
        frame: &mut Canvas,
        item: &paint::DisplayItem,
        fonts: FontChoice<'_>,
        images: Option<&ImageStore>,
        scale: f32,
    ) {
        match item {
            paint::DisplayItem::FillRect { rect, color } => {
                let edge = |value: f32, limit: u32| {
                    (value * scale).round().clamp(0.0, limit as f32) as u32
                };
                frame.fill(
                    [
                        edge(rect.x, frame.width),
                        edge(rect.y, frame.height),
                        edge(rect.right(), frame.width),
                        edge(rect.bottom(), frame.height),
                    ],
                    [color.r, color.g, color.b, color.a],
                );
            }
            paint::DisplayItem::FillRoundedRect { rect, radii, color } => {
                if let DisplayItem::FillRoundedRect {
                    left,
                    top,
                    right,
                    bottom,
                    radii,
                    rgba,
                } = Self::rounded_rect_item(rect, radii, color, scale)
                {
                    self.fill_rounded_rect(frame, [left, top, right, bottom], radii, |_, _| rgba);
                }
            }
            paint::DisplayItem::LinearGradient {
                rect,
                radii,
                tile,
                repeat_x,
                repeat_y,
                start,
                end,
                stops,
                shape,
            } => {
                let edge = |value: f32| (value * scale).round();
                let (left, top) = (edge(rect.x), edge(rect.y));
                let (right, bottom) = (edge(rect.right()), edge(rect.bottom()));
                let radii = Self::device_radii(radii, scale, right - left, bottom - top);
                if let Some(tile) = GradientTile::shaped(
                    tile,
                    [*repeat_x, *repeat_y],
                    (shape, *start, *end),
                    stops,
                    scale,
                ) {
                    self.fill_rounded_rect(frame, [left, top, right, bottom], radii, |x, y| {
                        tile.color_at(x, y)
                    });
                }
            }
            paint::DisplayItem::BackgroundImage {
                rect,
                radii,
                tile,
                repeat_x,
                repeat_y,
                image,
            } => match images {
                Some(images) => self.draw_background_image(
                    frame,
                    images,
                    image,
                    (rect, radii),
                    (tile, [*repeat_x, *repeat_y]),
                    scale,
                ),
                None => log::trace!("no image store to draw background {image:?}"),
            },
            paint::DisplayItem::BoxShadow {
                rect,
                radii,
                blur,
                color,
            } => {
                if let DisplayItem::BoxShadow {
                    left,
                    top,
                    right,
                    bottom,
                    radii,
                    sigma,
                    rgba,
                } = Self::box_shadow_item(rect, radii, *blur, color, scale)
                {
                    self.fill_box_shadow(frame, [left, top, right, bottom], radii, sigma, rgba);
                }
            }
            paint::DisplayItem::Text {
                x,
                baseline,
                font_size,
                letter_spacing,
                font,
                text,
                color,
                clip,
                snap_glyphs,
                synthetic_bold,
                synthetic_italic,
            } => {
                let synthesis = (*synthetic_bold, *synthetic_italic);
                let clip = clip.map(|clip| {
                    let edge = |value: f32, limit: u32| {
                        (value * scale).round().clamp(0.0, limit as f32) as u32
                    };
                    PixelBounds {
                        left: edge(clip.x, frame.width),
                        top: edge(clip.y, frame.height),
                        right: edge(clip.right(), frame.width),
                        bottom: edge(clip.bottom(), frame.height),
                    }
                });
                let rgba = [color.r, color.g, color.b, color.a];
                let outline = match fonts {
                    FontChoice::Single(font) => Some(font),
                    FontChoice::Collection(fonts) => fonts.outline(*font),
                    FontChoice::Bitmap => None,
                };
                match outline {
                    Some(font) => self.draw_outline_text(
                        frame,
                        font,
                        *font_size * scale,
                        *letter_spacing * scale,
                        *x * scale,
                        (*baseline * scale).round(),
                        text,
                        rgba,
                        clip,
                        *snap_glyphs,
                        synthesis,
                    ),
                    None => self.draw_text(
                        frame,
                        (*x * scale).round(),
                        (*baseline * scale).round(),
                        *font_size * scale,
                        *letter_spacing * scale,
                        text,
                        rgba,
                        clip,
                        synthesis,
                    ),
                }
            }
            paint::DisplayItem::StrokeLine {
                from,
                to,
                width,
                color,
            } => self.stroke_line(
                frame,
                (from.0 * scale, from.1 * scale),
                (to.0 * scale, to.1 * scale),
                *width * scale,
                [color.r, color.g, color.b, color.a],
            ),
            paint::DisplayItem::Image {
                rect,
                image,
                fit,
                position,
            } => match images {
                Some(images) => {
                    self.draw_image(frame, images, image, (rect, *fit, *position), scale)
                }
                None => log::trace!("no image store to draw {image:?}"),
            },
            paint::DisplayItem::Clip { .. }
            | paint::DisplayItem::BackdropBlur { .. }
            | paint::DisplayItem::BeginLayer { .. }
            | paint::DisplayItem::LayerEffect(_)
            | paint::DisplayItem::EndLayer => {}
        }
    }

    /// Strokes the segment `from`-`to` (device pixels) with round caps,
    /// `width` device pixels wide. Edge pixels are blended by their center's
    /// distance to the stroke's outline.
    fn stroke_line(
        &self,
        frame: &mut Canvas,
        (ax, ay): (f32, f32),
        (bx, by): (f32, f32),
        width: f32,
        rgba: [u8; 4],
    ) {
        let half = width.max(0.0) / 2.0;
        if half <= 0.0 {
            return;
        }
        log::trace!("stroke line ({ax}, {ay})-({bx}, {by}) half width {half}");
        let (dx, dy) = (bx - ax, by - ay);
        let length_squared = dx * dx + dy * dy;
        let range = |a: f32, b: f32, limit: u32| {
            (a.min(b) - half - 1.0).floor().clamp(0.0, limit as f32) as u32
                ..(a.max(b) + half + 1.0).ceil().clamp(0.0, limit as f32) as u32
        };
        for py in frame.kept(range(ay, by, frame.height)) {
            for px in range(ax, bx, frame.width) {
                let (x, y) = (px as f32 + 0.5, py as f32 + 0.5);
                let t = if length_squared > 0.0 {
                    (((x - ax) * dx + (y - ay) * dy) / length_squared).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let distance = (x - (ax + t * dx)).hypot(y - (ay + t * dy));
                let coverage = (half - distance + 0.5).clamp(0.0, 1.0);
                let alpha = (coverage * f32::from(rgba[3])).round() as u8;
                if alpha > 0 {
                    self.put_pixel(frame, px, py, [rgba[0], rgba[1], rgba[2], alpha]);
                }
            }
        }
    }

    /// Fills `rect` (CSS pixels) rounded by `radii` with tiles of `key`'s
    /// picture: the first at `tile`, repeated in the directions `repeat`
    /// allows. Tile edges snap to device pixels, so adjacent tiles neither
    /// overlap nor leave gaps; each tile is the picture resampled to the
    /// snapped size.
    fn draw_background_image(
        &self,
        frame: &mut Canvas,
        images: &ImageStore,
        key: &paint::ImageKey,
        (rect, radii): (&paint::Rect, &paint::CornerRadii),
        (tile, repeat): (&paint::Rect, [bool; 2]),
        scale: f32,
    ) {
        if !(tile.width > 0.0 && tile.height > 0.0) {
            return;
        }
        let edge = |value: f32| (value * scale).round();
        let (mut left, mut top) = (edge(rect.x), edge(rect.y));
        let (mut right, mut bottom) = (edge(rect.right()), edge(rect.bottom()));
        let radii = Self::device_radii(radii, scale, right - left, bottom - top);
        let (tile_left, tile_top) = (edge(tile.x), edge(tile.y));
        let tile_width = (edge(tile.right()) - tile_left).max(1.0);
        let tile_height = (edge(tile.bottom()) - tile_top).max(1.0);
        // With square corners, a direction that does not repeat only needs
        // the pixels its one tile covers.
        if radii.iter().flatten().all(|radius| *radius == 0.0) {
            if !repeat[0] {
                (left, right) = (left.max(tile_left), right.min(tile_left + tile_width));
            }
            if !repeat[1] {
                (top, bottom) = (top.max(tile_top), bottom.min(tile_top + tile_height));
            }
        }
        if right <= left
            || bottom <= top
            || right <= 0.0
            || bottom <= 0.0
            || left >= frame.width as f32
            || top >= frame.height as f32
        {
            return;
        }
        let (width, height) = (tile_width as u32, tile_height as u32);
        log::trace!(
            "background image {key:?}: {width}x{height} tiles at ({tile_left}, {tile_top})"
        );
        // The tile pixel under device pixel `(x, y)`, or `None` outside
        // every tile.
        let locate = |x: u32, y: u32| {
            let (x, y) = (x as f32 + 0.5 - tile_left, y as f32 + 0.5 - tile_top);
            let outside =
                |at: f32, size: f32, repeats: bool| !repeats && !(0.0..size).contains(&at);
            if outside(x, tile_width, repeat[0]) || outside(y, tile_height, repeat[1]) {
                return None;
            }
            Some((
                (x.rem_euclid(tile_width) as u32).min(width - 1),
                (y.rem_euclid(tile_height) as u32).min(height - 1),
            ))
        };
        let bounds = [left, top, right, bottom];
        if let Some(bitmap) = images.scaled(key, width, height) {
            self.fill_rounded_rect(frame, bounds, radii, |x, y| {
                locate(x, y).map_or([0; 4], |(x, y)| bitmap.pixel(x, y))
            });
        } else if let Some(bitmap) = images.original(key) {
            // Too large to resample into the cache: sample the nearest
            // source pixel directly.
            let (sx, sy) = (
                bitmap.width as f32 / width as f32,
                bitmap.height as f32 / height as f32,
            );
            self.fill_rounded_rect(frame, bounds, radii, |x, y| {
                locate(x, y).map_or([0; 4], |(x, y)| {
                    bitmap.pixel(
                        (((x as f32 + 0.5) * sx) as u32).min(bitmap.width - 1),
                        (((y as f32 + 0.5) * sy) as u32).min(bitmap.height - 1),
                    )
                })
            });
        } else {
            log::trace!("no picture for background {key:?}; nothing drawn");
        }
    }

    /// Draws `key`'s picture stretched over `rect` (CSS pixels) at `scale`
    /// device pixels per CSS pixel.
    fn draw_image(
        &self,
        frame: &mut Canvas,
        images: &ImageStore,
        key: &paint::ImageKey,
        (rect, fit, position): (
            &paint::Rect,
            paint::ObjectFit,
            (layout::LengthPercentage, layout::LengthPercentage),
        ),
        scale: f32,
    ) {
        let edge = |value: f32| (value * scale).round();
        let (left, top) = (edge(rect.x), edge(rect.y));
        let (right, bottom) = (edge(rect.right()), edge(rect.bottom()));
        if right <= left || bottom <= top {
            return;
        }
        // `object-fit` places the picture inside the content box; what falls
        // outside the box is cropped away.
        let natural = images
            .natural_size(key)
            .map_or((0.0, 0.0), |(w, h)| (w * scale, h * scale));
        let scale_position = |component| match component {
            layout::LengthPercentage::Px(px) => layout::LengthPercentage::Px(px * scale),
            percent => percent,
        };
        let position = (scale_position(position.0), scale_position(position.1));
        let (dx, dy, dw, dh) =
            fit.destination_at_position(natural, right - left, bottom - top, position);
        let (pic_left, pic_top) = ((left + dx).round(), (top + dy).round());
        let (pic_right, pic_bottom) = ((left + dx + dw).round(), (top + dy + dh).round());
        if pic_right <= pic_left || pic_bottom <= pic_top {
            return;
        }
        // The visible part of the picture, in frame pixels.
        let (clip_left, clip_top) = (pic_left.max(left), pic_top.max(top));
        let (clip_right, clip_bottom) = (pic_right.min(right), pic_bottom.min(bottom));
        if clip_right <= clip_left || clip_bottom <= clip_top {
            return;
        }
        let (left, top, right, bottom) = (pic_left, pic_top, pic_right, pic_bottom);
        // Skip pictures entirely outside the frame before resampling them.
        if right <= 0.0 || bottom <= 0.0 || left >= frame.width as f32 || top >= frame.height as f32
        {
            return;
        }
        let (width, height) = ((right - left) as u32, (bottom - top) as u32);
        log::trace!("draw image {key:?} {width}x{height} at ({left}, {top})");
        // Blends `sample(x, y)`, in picture pixels, over the visible part.
        let blit = |frame: &mut Canvas, sample: &dyn Fn(u32, u32) -> [u8; 4]| {
            let columns = clip_left.max(0.0) as u32..(clip_right as u32).min(frame.width);
            let rows = clip_top.max(0.0) as u32..(clip_bottom as u32).min(frame.height);
            for py in frame.kept(rows) {
                for px in columns.clone() {
                    let pixel = sample((px as f32 - left) as u32, (py as f32 - top) as u32);
                    if pixel[3] > 0 {
                        self.put_pixel(frame, px, py, pixel);
                    }
                }
            }
        };
        if let Some(bitmap) = images.scaled(key, width, height) {
            blit(frame, &|x, y| bitmap.pixel(x, y));
        } else if let Some(bitmap) = images.original(key) {
            // Too large to resample into the cache: sample the nearest
            // source pixel directly.
            let (sx, sy) = (
                bitmap.width as f32 / width as f32,
                bitmap.height as f32 / height as f32,
            );
            blit(frame, &|x, y| {
                let source_x = ((x as f32 + 0.5) * sx) as u32;
                let source_y = ((y as f32 + 0.5) * sy) as u32;
                bitmap.pixel(
                    source_x.min(bitmap.width - 1),
                    source_y.min(bitmap.height - 1),
                )
            });
        } else {
            log::trace!("no picture for {key:?}; nothing drawn");
        }
    }

    /// Draws `text` with `font` at an em size of `font_size` device pixels,
    /// starting at `x` on the `baseline` (device pixels). Glyphs advance
    /// exactly as [`layout::FontMetrics`] measures them for this font.
    #[allow(clippy::too_many_arguments)]
    fn draw_outline_text(
        &self,
        frame: &mut Canvas,
        font: &OutlineFont,
        font_size: f32,
        letter_spacing: f32,
        x: f32,
        baseline: f32,
        text: &str,
        rgba: [u8; 4],
        clip: Option<PixelBounds>,
        snap_glyphs: bool,
        (bold, italic): (bool, bool),
    ) {
        use ab_glyph::{Font, ScaleFont};
        if font_size <= 0.0 {
            log::trace!("skipping text at non-positive font size {font_size}");
            return;
        }
        log::trace!(
            "draw outline text {} chars at ({x}, {baseline}) size {font_size}",
            text.chars().count()
        );
        let scaled = font.font().as_scaled(font.px_scale(font_size));
        let (base_y, sub_y) = split_subpixel(baseline);
        // One lock per run; masks rasterized by earlier frames are reused.
        let mut cache = font.glyph_cache();
        let mut caret = x;
        for character in text.chars() {
            let id = scaled.glyph_id(character);
            let (base_x, sub_x) = split_subpixel(if snap_glyphs { caret.round() } else { caret });
            caret += scaled.h_advance(id) + letter_spacing;
            let Some(mask) = cache.mask(font.font(), id, scaled.scale(), (sub_x, sub_y)) else {
                log::trace!("no outline for {character:?}; nothing drawn");
                continue;
            };
            let origin = (base_x + i64::from(mask.left), base_y + i64::from(mask.top));
            if bold || italic {
                self.draw_synthetic_glyph(
                    frame,
                    mask,
                    origin,
                    font_size,
                    baseline,
                    rgba,
                    clip,
                    (bold, italic),
                );
                continue;
            }
            frame.blend_mask(mask, origin, rgba, clip);
        }
    }
}

impl Compositor {
    /// Draws one glyph `mask`, its top-left pixel at device `origin`,
    /// emboldened and/or slanted: each row of its coverage is shifted by [`SYNTHETIC_SLANT`] times
    /// its height above `baseline` (italic) and smeared right by
    /// `font_size / 24` device pixels (bold), sampling coverage linearly.
    #[allow(clippy::too_many_arguments)]
    fn draw_synthetic_glyph(
        &self,
        frame: &mut Canvas,
        mask: &GlyphMask,
        origin: (i64, i64),
        font_size: f32,
        baseline: f32,
        rgba: [u8; 4],
        clip: Option<PixelBounds>,
        (bold, italic): (bool, bool),
    ) {
        let (width, height) = (mask.width, mask.height);
        if width == 0 || height == 0 {
            return;
        }
        let coverage = &mask.coverage;
        let (min_x, min_y) = (origin.0 as f32, origin.1);
        let embolden = if bold {
            (font_size / 24.0).max(0.5)
        } else {
            0.0
        };
        let slant = if italic { SYNTHETIC_SLANT } else { 0.0 };
        for gy in 0..height {
            let row = &coverage[gy * width..(gy + 1) * width];
            let at = |column: f32| {
                let index = column.floor();
                let t = column - index;
                let get = |i: f32| {
                    if i < 0.0 || i >= width as f32 {
                        0.0
                    } else {
                        row[i as usize]
                    }
                };
                get(index) * (1.0 - t) + get(index + 1.0) * t
            };
            let py = min_y + gy as i64;
            if py < 0 {
                continue;
            }
            let shift = slant * (baseline - (py as f32 + 0.5));
            let start = (min_x + shift).floor() as i64;
            let end = (min_x + width as f32 + embolden + shift).ceil() as i64 + 1;
            for px in start.max(0)..end {
                let column = px as f32 - min_x - shift;
                let mut value = at(column);
                if embolden > 0.0 {
                    value = value
                        .max(at(column - embolden))
                        .max(at(column - embolden / 2.0));
                }
                if !PixelBounds::allows(clip, px as u32, py as u32) {
                    continue;
                }
                let alpha = (value.clamp(0.0, 1.0) * f32::from(rgba[3])).round() as u8;
                if alpha > 0 {
                    self.put_pixel(
                        frame,
                        px as u32,
                        py as u32,
                        [rgba[0], rgba[1], rgba[2], alpha],
                    );
                }
            }
        }
    }
}

/// Composites `rgba` over the RGBA8 `destination` pixel (source-over,
/// straight alpha).
///
/// Most destinations are opaque (the page is cleared to white), and then
/// the blend divides only by the constant 255, which compiles to a multiply
/// and shift; the general case divides by the variable output alpha. Both
/// give the same result as the general formula.
#[inline]
/// Combines a mask layer's coverage `source` with the combined coverage of
/// the layers below it (CSS Masking 1 §6.5, Porter-Duff operators).
fn composite_mask(operator: paint::MaskComposite, source: f32, below: f32) -> f32 {
    match operator {
        paint::MaskComposite::Add => source + below - source * below,
        paint::MaskComposite::Subtract => source * (1.0 - below),
        paint::MaskComposite::Intersect => source * below,
        paint::MaskComposite::Exclude => source * (1.0 - below) + below * (1.0 - source),
    }
}

/// A [`paint::ClipShape`] in a layer surface's device pixels.
enum DeviceShape {
    Rect([f32; 4]),
    /// The bounds `[left, top, right, bottom]` and each corner's `(rx, ry)`
    /// in top-left, top-right, bottom-right, bottom-left order.
    Rounded([f32; 4], [(f32, f32); 4]),
    /// The center and radii.
    Ellipse(f32, f32, f32, f32),
    Polygon(Vec<(f32, f32)>, bool),
}

impl DeviceShape {
    fn new(shape: &paint::ClipShape, scale: f32, origin: (i32, i32)) -> Self {
        let x = |value: f32| value * scale - origin.0 as f32;
        let y = |value: f32| value * scale - origin.1 as f32;
        let bounds = |rect: &paint::Rect| [x(rect.x), y(rect.y), x(rect.right()), y(rect.bottom())];
        match shape {
            paint::ClipShape::Rect(rect) => Self::Rect(bounds(rect)),
            paint::ClipShape::RoundedRect { rect, radii } => Self::Rounded(
                bounds(rect),
                radii
                    .into_array()
                    .map(|radius| (radius.horizontal * scale, radius.vertical * scale)),
            ),
            paint::ClipShape::Ellipse(rect) => Self::Ellipse(
                x(rect.x + rect.width / 2.0),
                y(rect.y + rect.height / 2.0),
                rect.width * scale / 2.0,
                rect.height * scale / 2.0,
            ),
            paint::ClipShape::Polygon { points, even_odd } => Self::Polygon(
                points.iter().map(|&(px, py)| (x(px), y(py))).collect(),
                *even_odd,
            ),
        }
    }

    /// The device-pixel bounds `[left, top, right, bottom]` of the shape.
    fn bounds(&self) -> [f32; 4] {
        match self {
            Self::Rect(bounds) | Self::Rounded(bounds, _) => *bounds,
            Self::Ellipse(cx, cy, rx, ry) => [cx - rx, cy - ry, cx + rx, cy + ry],
            Self::Polygon(points, _) => {
                if points.len() < 3 {
                    return [0.0; 4];
                }
                points.iter().fold(
                    [
                        f32::INFINITY,
                        f32::INFINITY,
                        f32::NEG_INFINITY,
                        f32::NEG_INFINITY,
                    ],
                    |[l, t, r, b], &(x, y)| [l.min(x), t.min(y), r.max(x), b.max(y)],
                )
            }
        }
    }

    /// Whether the point `(px, py)` is inside the shape.
    fn contains(&self, px: f32, py: f32) -> bool {
        match self {
            Self::Rect([l, t, r, b]) => px >= *l && px < *r && py >= *t && py < *b,
            Self::Rounded([l, t, r, b], radii) => {
                if !(px >= *l && px < *r && py >= *t && py < *b) {
                    return false;
                }
                // The center of each corner's arc and whether the point is
                // in that corner's square.
                let corners = [
                    (
                        *l + radii[0].0,
                        *t + radii[0].1,
                        px < *l + radii[0].0,
                        py < *t + radii[0].1,
                    ),
                    (
                        *r - radii[1].0,
                        *t + radii[1].1,
                        px > *r - radii[1].0,
                        py < *t + radii[1].1,
                    ),
                    (
                        *r - radii[2].0,
                        *b - radii[2].1,
                        px > *r - radii[2].0,
                        py > *b - radii[2].1,
                    ),
                    (
                        *l + radii[3].0,
                        *b - radii[3].1,
                        px < *l + radii[3].0,
                        py > *b - radii[3].1,
                    ),
                ];
                corners
                    .iter()
                    .zip(radii)
                    .all(|(&(cx, cy, in_x, in_y), &(rx, ry))| {
                        !(in_x && in_y && rx > 0.0 && ry > 0.0)
                            || ((px - cx) / rx).powi(2) + ((py - cy) / ry).powi(2) <= 1.0
                    })
            }
            Self::Ellipse(cx, cy, rx, ry) => {
                *rx > 0.0 && *ry > 0.0 && ((px - cx) / rx).powi(2) + ((py - cy) / ry).powi(2) <= 1.0
            }
            Self::Polygon(points, even_odd) => {
                if points.len() < 3 {
                    return false;
                }
                let (mut crossings, mut winding) = (false, 0_i32);
                for (index, &(x0, y0)) in points.iter().enumerate() {
                    let (x1, y1) = points[(index + 1) % points.len()];
                    if (y0 <= py) != (y1 <= py) {
                        let at = x0 + (py - y0) / (y1 - y0) * (x1 - x0);
                        if px < at {
                            crossings = !crossings;
                            winding += if y1 > y0 { 1 } else { -1 };
                        }
                    }
                }
                if *even_odd { crossings } else { winding != 0 }
            }
        }
    }

    /// Multiplies `coverage`, one value per pixel of the rows starting at
    /// `first_row` of a surface `width` pixels wide, by this shape's
    /// antialiased coverage of each pixel.
    fn multiply(&self, coverage: &mut [f32], width: u32, first_row: u32) {
        const GRID: usize = 3;
        let [left, top, right, bottom] = self.bounds();
        let exact = matches!(self, Self::Rect(_));
        for (index, value) in coverage.iter_mut().enumerate() {
            let (px, py) = (
                (index % width as usize) as f32,
                (index / width as usize + first_row as usize) as f32,
            );
            if px + 1.0 <= left || px >= right || py + 1.0 <= top || py >= bottom {
                *value = 0.0;
            } else if exact {
                let across = (px + 1.0).min(right) - px.max(left);
                let down = (py + 1.0).min(bottom) - py.max(top);
                *value *= (across * down).clamp(0.0, 1.0);
            } else {
                let mut inside = 0;
                for sy in 0..GRID {
                    for sx in 0..GRID {
                        let (x, y) = (
                            px + (sx as f32 + 0.5) / GRID as f32,
                            py + (sy as f32 + 0.5) / GRID as f32,
                        );
                        inside += usize::from(self.contains(x, y));
                    }
                }
                *value *= inside as f32 / (GRID * GRID) as f32;
            }
        }
    }
}

fn blend_pixel(destination: &mut [u8; 4], rgba: [u8; 4]) {
    let alpha = u32::from(rgba[3]);
    if alpha == 255 {
        *destination = rgba;
        return;
    }
    if destination[3] == 255 {
        let keep = 255 - alpha;
        for channel in 0..3 {
            destination[channel] = ((u32::from(rgba[channel]) * alpha
                + u32::from(destination[channel]) * keep)
                / 255) as u8;
        }
        return;
    }
    let destination_alpha = u32::from(destination[3]) * (255 - alpha) / 255;
    let out_alpha = alpha + destination_alpha;
    if out_alpha == 0 {
        destination.copy_from_slice(&[0, 0, 0, 0]);
        return;
    }
    for channel in 0..3 {
        let blended = (u32::from(rgba[channel]) * alpha
            + u32::from(destination[channel]) * destination_alpha)
            / out_alpha;
        destination[channel] = blended as u8;
    }
    destination[3] = out_alpha as u8;
}

/// The complementary error function, `1 - erf(x)`, to within about 1e-7
/// (Abramowitz and Stegun 7.1.26 gives erf to 1.5e-7).
fn erfc(x: f32) -> f32 {
    let t = 1.0 / (1.0 + 0.327_591_1 * x.abs());
    let polynomial = t
        * (0.254_829_6
            + t * (-0.284_496_74 + t * (1.421_413_8 + t * (-1.453_152_1 + t * 1.061_405_4))));
    let tail = polynomial * (-x * x).exp();
    if x >= 0.0 { tail } else { 2.0 - tail }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backdrop_blur_averages_existing_pixels_inside_its_region() {
        let red = paint::Color {
            r: 255,
            g: 0,
            b: 0,
            a: 255,
        };
        let blue = paint::Color {
            r: 0,
            g: 0,
            b: 255,
            a: 255,
        };
        let list = paint::DisplayList {
            items: vec![
                paint::DisplayItem::FillRect {
                    rect: paint::Rect {
                        x: 0.0,
                        y: 0.0,
                        width: 4.0,
                        height: 4.0,
                    },
                    color: red,
                },
                paint::DisplayItem::FillRect {
                    rect: paint::Rect {
                        x: 4.0,
                        y: 0.0,
                        width: 4.0,
                        height: 4.0,
                    },
                    color: blue,
                },
                paint::DisplayItem::BackdropBlur {
                    rect: paint::Rect {
                        x: 3.0,
                        y: 0.0,
                        width: 3.0,
                        height: 4.0,
                    },
                    blur: 2.0,
                },
            ],
        };
        let frame = Compositor::new(8, 4).compose_paint(&list);
        let offset = (frame.width as usize + 4) * 4;
        assert_eq!(&frame.pixels[offset..offset + 3], &[85, 0, 170]);
        assert_eq!(frame.pixels[(frame.width as usize + 7) * 4 + 2], 255);
    }

    #[test]
    fn empty_list_yields_cleared_frame_of_viewport_size() {
        let frame = Compositor::new(4, 2).compose(&[]);
        assert_eq!((frame.width, frame.height), (4, 2));
        assert_eq!(frame.pixels.len(), 4 * 2 * 4);
        assert!(
            frame
                .pixels
                .chunks(4)
                .all(|px| px == Compositor::CLEAR_COLOR)
        );
    }

    #[test]
    fn rounded_rects_leave_corners_clear_and_fill_the_middle() {
        let radius = paint::CornerRadius {
            horizontal: 4.0,
            vertical: 4.0,
        };
        let list = paint::DisplayList {
            items: vec![paint::DisplayItem::FillRoundedRect {
                rect: paint::Rect {
                    x: 0.0,
                    y: 0.0,
                    width: 10.0,
                    height: 10.0,
                },
                radii: paint::CornerRadii::from_array([radius; 4]),
                color: paint::Color {
                    r: 0,
                    g: 0,
                    b: 0,
                    a: 255,
                },
            }],
        };
        for scale in [1.0, 2.0] {
            let size = (10.0 * scale) as u32;
            let compositor = Compositor::new(size, size);
            // `compose_paint_with_font` draws through the same helper, but
            // needs a font file, so the scaled case calls it directly.
            let frame = if scale == 1.0 {
                compositor.compose_paint(&list)
            } else {
                let paint::DisplayItem::FillRoundedRect { rect, radii, color } = &list.items[0]
                else {
                    unreachable!()
                };
                compositor.compose(&[Compositor::rounded_rect_item(rect, radii, color, scale)])
            };
            let pixel = |x: u32, y: u32| {
                let offset = ((y * size + x) * 4) as usize;
                frame.pixels[offset..offset + 4].to_vec()
            };
            let last = size - 1;
            for (x, y) in [(0, 0), (last, 0), (0, last), (last, last)] {
                assert_eq!(pixel(x, y), Compositor::CLEAR_COLOR, "corner at {scale}x");
            }
            assert_eq!(pixel(size / 2, 0), [0, 0, 0, 255]);
            assert_eq!(pixel(0, size / 2), [0, 0, 0, 255]);
            assert_eq!(pixel(size / 2, size / 2), [0, 0, 0, 255]);
            // A pixel the curve crosses is blended rather than hard-edged.
            let edge = pixel(scale as u32, scale as u32);
            assert!(edge[0] > 0 && edge[0] < 255, "anti-aliased edge {edge:?}");
        }
    }

    #[test]
    fn text_at_ten_pixels_draws_unscaled_glyphs_above_the_baseline() {
        let frame = Compositor::new(8, 10).compose(&[DisplayItem::Text {
            x: 0.0,
            baseline: 8.0,
            font_size: BitmapFont::UNITS_PER_EM,
            text: "I".into(),
            rgba: [0, 0, 0, 255],
        }]);
        let pixel = |x: u32, y: u32| {
            let offset = ((y * 8 + x) * 4) as usize;
            &frame.pixels[offset..offset + 4]
        };
        // The top row of `I` is solid and sits 7 rows above the baseline.
        assert_eq!(pixel(0, 1), [0, 0, 0, 255]);
        assert_eq!(pixel(4, 1), [0, 0, 0, 255]);
        assert_eq!(pixel(0, 0), Compositor::CLEAR_COLOR);
        assert_eq!(pixel(0, 8), Compositor::CLEAR_COLOR);
    }

    #[test]
    fn doubled_font_size_doubles_glyph_size() {
        let frame = Compositor::new(12, 16).compose(&[DisplayItem::Text {
            x: 0.0,
            baseline: 14.0,
            font_size: BitmapFont::UNITS_PER_EM * 2.0,
            text: "I".into(),
            rgba: [0, 0, 0, 255],
        }]);
        let dark = frame
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .filter(|pixel| *pixel == [0, 0, 0, 255])
            .count();
        // `I` has 5 + 5 + 5 lit cells (two bars and a 5-row stem); at scale 2
        // each cell is 4 pixels.
        assert_eq!(dark, 15 * 4);
    }

    #[test]
    fn paint_letter_spacing_moves_the_next_bitmap_glyph() {
        let list = paint::DisplayList {
            items: vec![paint::DisplayItem::Text {
                snap_glyphs: false,
                x: 0.0,
                baseline: 8.0,
                font_size: BitmapFont::UNITS_PER_EM,
                letter_spacing: 4.0,
                font: paint::FontId::DEFAULT,
                text: "II".into(),
                color: paint::Color {
                    r: 0,
                    g: 0,
                    b: 0,
                    a: 255,
                },
                synthetic_bold: false,
                synthetic_italic: false,
                clip: None,
            }],
        };
        let frame = Compositor::new(16, 10).compose_paint(&list);

        assert_eq!(pixel(&frame, 6, 1), Compositor::CLEAR_COLOR);
        assert_eq!(pixel(&frame, 10, 1), [0, 0, 0, 255]);
    }

    fn pixel(frame: &Frame, x: u32, y: u32) -> [u8; 4] {
        let offset = ((y * frame.width + x) * 4) as usize;
        frame.pixels[offset..offset + 4].try_into().unwrap()
    }

    fn color(r: u8, g: u8, b: u8, a: u8) -> paint::Color {
        paint::Color { r, g, b, a }
    }

    fn fill(x: f32, y: f32, width: f32, height: f32, color: paint::Color) -> paint::DisplayItem {
        paint::DisplayItem::FillRect {
            rect: paint::Rect {
                x,
                y,
                width,
                height,
            },
            color,
        }
    }

    fn text_item(text: &str, bold: bool, italic: bool) -> paint::DisplayItem {
        paint::DisplayItem::Text {
            snap_glyphs: false,
            synthetic_bold: bold,
            synthetic_italic: italic,
            x: 4.0,
            baseline: 30.0,
            font_size: 24.0,
            letter_spacing: 0.0,
            font: paint::FontId::DEFAULT,
            text: text.into(),
            color: color(0, 0, 0, 255),
            clip: None,
        }
    }

    fn inked(frame: &Frame) -> usize {
        frame
            .pixels
            .chunks(4)
            .filter(|pixel| pixel[..3] != [255, 255, 255])
            .count()
    }

    #[test]
    fn clips_limit_drawing_until_cleared() {
        let red = color(255, 0, 0, 255);
        let list = paint::DisplayList {
            items: vec![
                paint::DisplayItem::Clip {
                    rect: Some(paint::Rect {
                        x: 2.0,
                        y: 2.0,
                        width: 4.0,
                        height: 4.0,
                    }),
                },
                fill(0.0, 0.0, 10.0, 10.0, red),
                paint::DisplayItem::Clip { rect: None },
                fill(8.0, 8.0, 2.0, 2.0, red),
            ],
        };
        let frame = Compositor::new(10, 10).compose_paint(&list);
        assert_eq!(pixel(&frame, 3, 3), [255, 0, 0, 255]);
        assert_eq!(pixel(&frame, 1, 1), [255, 255, 255, 255]);
        assert_eq!(pixel(&frame, 7, 3), [255, 255, 255, 255]);
        assert_eq!(pixel(&frame, 9, 9), [255, 0, 0, 255]);
    }

    #[test]
    fn layers_blend_as_a_group_restore_the_outer_clip_and_scale() {
        let items = vec![
            paint::DisplayItem::Clip {
                rect: Some(paint::Rect {
                    x: 0.0,
                    y: 0.0,
                    width: 5.0,
                    height: 10.0,
                }),
            },
            paint::DisplayItem::BeginLayer {
                opacity: 0.5,
                filter: Default::default(),
                transform: Some(paint::Affine::translate(2.0, 0.0)),
            },
            fill(0.0, 0.0, 4.0, 4.0, color(255, 0, 0, 255)),
            fill(0.0, 0.0, 4.0, 4.0, color(0, 0, 255, 255)),
            paint::DisplayItem::EndLayer,
            fill(0.0, 8.0, 10.0, 2.0, color(0, 0, 0, 255)),
        ];
        let list = paint::DisplayList { items };
        for scale in [1.0, 2.0] {
            let size = (10.0 * scale) as u32;
            let frame = Compositor::new(size, size).compose_page(
                &list,
                &FontCollection::new(None),
                &ImageStore::default(),
                scale,
            );
            let at = |x: f32, y: f32| pixel(&frame, (x * scale) as u32, (y * scale) as u32);
            // The blue square, moved right by 2, blended at half opacity
            // with no red from beneath it.
            assert_eq!(at(3.0, 1.0), [127, 127, 255, 255], "scale {scale}");
            assert_eq!(at(1.0, 1.0), [255, 255, 255, 255], "scale {scale}");
            // The outer clip cuts the layer off at x = 5 ...
            assert_eq!(at(5.5, 1.0), [255, 255, 255, 255], "scale {scale}");
            // ... and still applies after it ends.
            assert_eq!(at(3.0, 9.0), [0, 0, 0, 255], "scale {scale}");
            assert_eq!(at(7.0, 9.0), [255, 255, 255, 255], "scale {scale}");
        }
    }

    /// A 10x10 CSS pixel page with one red layer carrying `effects`.
    fn effect_frame(effects: Vec<paint::LayerEffect>, scale: f32) -> Frame {
        let mut items = vec![paint::DisplayItem::BeginLayer {
            opacity: 1.0,
            transform: None,
            filter: Default::default(),
        }];
        items.extend(effects.into_iter().map(paint::DisplayItem::LayerEffect));
        items.push(fill(0.0, 0.0, 10.0, 10.0, color(255, 0, 0, 255)));
        items.push(paint::DisplayItem::EndLayer);
        let size = (10.0 * scale) as u32;
        Compositor::new(size, size).compose_page(
            &paint::DisplayList { items },
            &FontCollection::new(None),
            &ImageStore::default(),
            scale,
        )
    }

    const RED: [u8; 4] = [255, 0, 0, 255];
    const WHITE: [u8; 4] = [255, 255, 255, 255];

    #[test]
    fn clip_shapes_keep_only_pixels_inside_them() {
        let rect = |x: f32, y: f32, width: f32, height: f32| paint::Rect {
            x,
            y,
            width,
            height,
        };
        for scale in [1.0, 2.0] {
            let at = |frame: &Frame, x: f32, y: f32| {
                pixel(frame, (x * scale) as u32, (y * scale) as u32)
            };
            let frame = effect_frame(
                vec![paint::LayerEffect::Shape(paint::ClipShape::Rect(rect(
                    2.0, 2.0, 4.0, 4.0,
                )))],
                scale,
            );
            assert_eq!(at(&frame, 3.0, 3.0), RED, "rect inside at {scale}x");
            assert_eq!(at(&frame, 7.0, 3.0), WHITE, "rect outside at {scale}x");
            let frame = effect_frame(
                vec![paint::LayerEffect::Shape(paint::ClipShape::Ellipse(rect(
                    0.0, 0.0, 10.0, 10.0,
                )))],
                scale,
            );
            assert_eq!(at(&frame, 5.0, 5.0), RED, "ellipse center at {scale}x");
            assert_eq!(at(&frame, 0.5, 0.5), WHITE, "ellipse corner at {scale}x");
            let frame = effect_frame(
                vec![paint::LayerEffect::Shape(paint::ClipShape::Polygon {
                    points: vec![(0.0, 0.0), (10.0, 0.0), (0.0, 10.0)],
                    even_odd: false,
                })],
                scale,
            );
            assert_eq!(at(&frame, 2.0, 2.0), RED, "triangle inside at {scale}x");
            assert_eq!(at(&frame, 8.0, 8.0), WHITE, "triangle outside at {scale}x");
            let frame = effect_frame(
                vec![paint::LayerEffect::Shape(paint::ClipShape::Rect(rect(
                    0.0, 0.0, 0.0, 0.0,
                )))],
                scale,
            );
            assert_eq!(at(&frame, 5.0, 5.0), WHITE, "empty clip hides at {scale}x");
        }
    }

    #[test]
    fn mask_layers_combine_with_their_composite_operator() {
        let layer = |x: f32, y: f32, width: f32, height: f32, composite| paint::MaskLayerItems {
            items: vec![fill(x, y, width, height, color(0, 0, 0, 255))],
            composite,
        };
        let masked = |layers: Vec<paint::MaskLayerItems>| {
            effect_frame(vec![paint::LayerEffect::Mask(layers)], 1.0)
        };
        // Top layer covers the top half, the layer below the left half.
        let top = |composite| layer(0.0, 0.0, 10.0, 5.0, composite);
        let below = layer(0.0, 0.0, 5.0, 10.0, paint::MaskComposite::Add);
        let probes = [(2, 2), (7, 2), (2, 7), (7, 7)];
        let colors = |composite| {
            let frame = masked(vec![top(composite), below.clone()]);
            probes.map(|(x, y)| pixel(&frame, x, y) == RED)
        };
        assert_eq!(colors(paint::MaskComposite::Add), [true, true, true, false]);
        assert_eq!(
            colors(paint::MaskComposite::Subtract),
            [false, true, false, false]
        );
        assert_eq!(
            colors(paint::MaskComposite::Intersect),
            [true, false, false, false]
        );
        assert_eq!(
            colors(paint::MaskComposite::Exclude),
            [false, true, true, false]
        );
        // A gradient mask fades the layer out.
        let gradient = paint::MaskLayerItems {
            items: vec![paint::DisplayItem::LinearGradient {
                rect: paint::Rect {
                    x: 0.0,
                    y: 0.0,
                    width: 10.0,
                    height: 10.0,
                },
                radii: paint::CornerRadii::default(),
                tile: paint::Rect {
                    x: 0.0,
                    y: 0.0,
                    width: 10.0,
                    height: 10.0,
                },
                repeat_x: false,
                repeat_y: false,
                start: (0.0, 0.0),
                end: (10.0, 0.0),
                stops: vec![
                    paint::GradientStop {
                        offset: 0.0,
                        color: color(0, 0, 0, 255),
                    },
                    paint::GradientStop {
                        offset: 1.0,
                        color: color(0, 0, 0, 0),
                    },
                ],
                shape: paint::GradientShape::Linear,
            }],
            composite: paint::MaskComposite::Add,
        };
        let frame = masked(vec![gradient]);
        let (left, right) = (pixel(&frame, 0, 5), pixel(&frame, 9, 5));
        assert!(left[1] < 40, "nearly opaque red: {left:?}");
        assert!(right[1] > 200, "nearly transparent over white: {right:?}");
    }

    #[test]
    fn filtered_layers_invert_and_blur_their_content_only() {
        let layer = |filter: Vec<paint::FilterFunction>, transform| {
            vec![
                fill(0.0, 0.0, 20.0, 20.0, color(255, 255, 255, 255)),
                paint::DisplayItem::BeginLayer {
                    opacity: 1.0,
                    filter: filter.into(),
                    transform,
                },
                fill(6.0, 6.0, 8.0, 8.0, color(255, 0, 0, 255)),
                paint::DisplayItem::EndLayer,
            ]
        };
        let compose = |items| {
            Compositor::new(20, 20).compose_page(
                &paint::DisplayList { items },
                &FontCollection::new(None),
                &ImageStore::default(),
                1.0,
            )
        };
        for transform in [None, Some(paint::Affine::translate(1.0, 0.0))] {
            let dx = u32::from(transform.is_some());
            let inverted = compose(layer(vec![paint::FilterFunction::Invert(1.0)], transform));
            assert_eq!(pixel(&inverted, 10 + dx, 10), [0, 255, 255, 255]);
            // Transparent surroundings are not inverted onto the page.
            assert_eq!(pixel(&inverted, 2, 2), [255, 255, 255, 255]);
            let blurred = compose(layer(vec![paint::FilterFunction::Blur(2.0)], transform));
            let edge = pixel(&blurred, 6 + dx, 10);
            assert!(edge[1] > 0 && edge[1] < 255, "edge softened: {edge:?}");
            // Blur spreads color past the original square.
            assert_ne!(pixel(&blurred, 4 + dx, 10), [255, 255, 255, 255]);
            let center = pixel(&blurred, 10 + dx, 10);
            assert!(center[1] < 64 && center[3] == 255, "{center:?}");
        }
    }

    #[test]
    fn transformed_layers_draw_content_from_outside_the_frame() {
        // The square starts left of the frame and is moved into it.
        let list = paint::DisplayList {
            items: vec![
                paint::DisplayItem::BeginLayer {
                    opacity: 1.0,
                    filter: Default::default(),
                    transform: Some(paint::Affine::translate(20.0, 0.0)),
                },
                fill(-15.0, 0.0, 10.0, 10.0, color(255, 0, 0, 255)),
                paint::DisplayItem::EndLayer,
            ],
        };
        let frame = Compositor::new(20, 10).compose_paint(&list);
        assert_eq!(pixel(&frame, 7, 5), [255, 0, 0, 255]);
        assert_eq!(pixel(&frame, 2, 5), [255, 255, 255, 255]);
        // A singular transform draws nothing.
        let flat = paint::DisplayList {
            items: vec![
                paint::DisplayItem::BeginLayer {
                    opacity: 1.0,
                    filter: Default::default(),
                    transform: Some(paint::Affine {
                        a: 0.0,
                        d: 0.0,
                        ..paint::Affine::IDENTITY
                    }),
                },
                fill(0.0, 0.0, 10.0, 10.0, color(255, 0, 0, 255)),
                paint::DisplayItem::EndLayer,
            ],
        };
        assert_eq!(inked(&Compositor::new(20, 10).compose_paint(&flat)), 0);
    }

    #[test]
    fn synthetic_bold_and_italic_change_outline_glyphs() {
        let Some(font) = crate::fonts::tests::system_font() else {
            return;
        };
        let draw = |bold, italic| {
            Compositor::new(80, 40).compose_paint_with_font(
                &paint::DisplayList {
                    items: vec![text_item("Il", bold, italic)],
                },
                &font,
                1.0,
            )
        };
        let regular = draw(false, false);
        let bold = draw(true, false);
        let italic = draw(false, true);
        assert!(inked(&bold) > inked(&regular));
        assert_ne!(italic, regular);
        // Rows above the baseline lean right.
        let first_ink =
            |frame: &Frame, y: u32| (0..80).find(|&x| pixel(frame, x, y)[..3] != [255, 255, 255]);
        let top = (0..40).find(|&y| first_ink(&regular, y).is_some()).unwrap();
        assert!(first_ink(&italic, top).unwrap() > first_ink(&regular, top).unwrap());
    }

    #[test]
    fn font_synthesis_skips_faces_that_already_match() {
        use layout::FontMetrics;
        let Some(font) = crate::fonts::tests::system_font() else {
            return;
        };
        let mut fonts = FontCollection::new(Some(font.clone()));
        fonts.add_font("Face", (700, 700), true, font.clone());
        fonts.add_font("Face", (400, 400), false, font);
        let bold_italic = fonts.select_font(&["Face".into()], 700, true);
        assert_eq!(fonts.font_synthesis(bold_italic, 700, true), (false, false));
        let regular = fonts.select_font(&["Face".into()], 400, false);
        assert_eq!(fonts.font_synthesis(regular, 400, false), (false, false));
        assert_eq!(fonts.font_synthesis(regular, 700, false), (true, false));
        assert_eq!(
            fonts.font_synthesis(layout::FontId::DEFAULT, 800, true),
            (true, true)
        );
    }

    #[test]
    fn outline_text_is_drawn_at_device_scale_within_its_advance() {
        use layout::FontMetrics;
        let Some(font) = crate::fonts::tests::system_font() else {
            return;
        };
        let black = paint::Color {
            r: 0,
            g: 0,
            b: 0,
            a: 255,
        };
        let list = paint::DisplayList {
            items: vec![paint::DisplayItem::Text {
                snap_glyphs: false,
                synthetic_bold: false,
                synthetic_italic: false,
                x: 4.0,
                baseline: 20.0,
                font_size: 16.0,
                letter_spacing: 0.0,
                font: paint::FontId::DEFAULT,
                text: "Hi".into(),
                color: black,
                clip: None,
            }],
        };
        let scale = 2.0;
        let frame = Compositor::new(120, 60).compose_paint_with_font(&list, &font, scale);
        let inked: Vec<(u32, u32)> = frame
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, pixel)| *pixel != Compositor::CLEAR_COLOR)
            .map(|(index, _)| (index as u32 % 120, index as u32 / 120))
            .collect();
        assert!(!inked.is_empty());
        // Anti-aliased edges produce partially covered (gray) pixels.
        assert!(
            frame
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .any(|p| p[0] > 0 && p[0] < 255)
        );
        // Ink stays within the run's measured advance and above the
        // baseline, both scaled to device pixels.
        let right = (4.0 + font.text_width("Hi", 16.0)) * scale;
        let ascent = font.vertical_metrics(16.0).ascent * scale;
        for (x, y) in inked {
            assert!(x as f32 >= 4.0 * scale - 1.0 && (x as f32) < right + 1.0);
            assert!(y as f32 >= 20.0 * scale - ascent - 1.0 && (y as f32) < 20.0 * scale + 1.0);
        }
    }

    #[test]
    fn scaled_compose_fills_rects_in_device_pixels() {
        let Some(font) = crate::fonts::tests::system_font() else {
            return;
        };
        let list = paint::DisplayList {
            items: vec![paint::DisplayItem::FillRect {
                rect: paint::Rect {
                    x: 1.0,
                    y: 1.0,
                    width: 2.0,
                    height: 1.0,
                },
                color: paint::Color {
                    r: 255,
                    g: 0,
                    b: 0,
                    a: 255,
                },
            }],
        };
        let frame = Compositor::new(8, 8).compose_paint_with_font(&list, &font, 2.0);
        let red = frame
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .filter(|pixel| *pixel == [255, 0, 0, 255])
            .count();
        assert_eq!(red, 4 * 2);
        assert_eq!(
            &frame.pixels[(2 * 8 + 2) * 4..(2 * 8 + 2) * 4 + 4],
            [255, 0, 0, 255]
        );
    }

    #[test]
    fn blurred_shadows_fade_across_their_edges() {
        let frame = Compositor::new(60, 20).compose(&[DisplayItem::BoxShadow {
            left: 20.0,
            top: 0.0,
            right: 40.0,
            bottom: 20.0,
            radii: [[0.0; 2]; 4],
            sigma: 4.0,
            rgba: [0, 0, 0, 255],
        }]);
        let alpha_over_white = |x: u32| 255 - frame.pixels[((10 * 60 + x) * 4) as usize];
        // Fully dark in the middle, about half dark at the edge, and fading
        // to nothing three standard deviations out.
        assert!(alpha_over_white(30) >= 240, "{}", alpha_over_white(30));
        assert!(
            (100..=155).contains(&alpha_over_white(20)),
            "{}",
            alpha_over_white(20)
        );
        assert!(alpha_over_white(8) <= 2, "{}", alpha_over_white(8));
        assert!(alpha_over_white(14) > alpha_over_white(10));
    }

    #[test]
    fn unblurred_shadows_have_sharp_edges_and_rounded_corners() {
        let frame = Compositor::new(20, 20).compose(&[DisplayItem::BoxShadow {
            left: 2.0,
            top: 2.0,
            right: 18.0,
            bottom: 18.0,
            radii: [[6.0; 2]; 4],
            sigma: 0.0,
            rgba: [255, 0, 0, 255],
        }]);
        let pixel = |x: u32, y: u32| {
            let offset = ((y * 20 + x) * 4) as usize;
            [frame.pixels[offset], frame.pixels[offset + 1]]
        };
        assert_eq!(pixel(10, 10), [255, 0]);
        assert_eq!(pixel(1, 10), [255, 255]);
        // The corner is cut away, but the straight edge next to it is not.
        assert_eq!(pixel(2, 2), [255, 255]);
        assert_eq!(pixel(2, 10), [255, 0]);
    }

    #[test]
    fn stroked_lines_cover_the_segment_and_leave_the_rest_clear() {
        let red = paint::Color {
            r: 255,
            g: 0,
            b: 0,
            a: 255,
        };
        let list = paint::DisplayList {
            items: vec![paint::DisplayItem::StrokeLine {
                from: (2.0, 5.0),
                to: (8.0, 5.0),
                width: 2.0,
                color: red,
            }],
        };
        let frame = Compositor::new(10, 10).compose_paint(&list);
        let pixel = |x: u32, y: u32| -> [u8; 4] {
            let offset = ((y * frame.width + x) * 4) as usize;
            frame.pixels[offset..offset + 4].try_into().unwrap()
        };
        assert_eq!(pixel(5, 4), [255, 0, 0, 255]);
        assert_eq!(pixel(5, 5), [255, 0, 0, 255]);
        assert_eq!(pixel(5, 8), Compositor::CLEAR_COLOR);
        assert_eq!(pixel(0, 5), Compositor::CLEAR_COLOR);
    }

    #[test]
    fn compose_paint_keeps_stroke_lines_in_paint_order() {
        let color = |r, b| paint::Color { r, g: 0, b, a: 255 };
        let list = paint::DisplayList {
            items: vec![
                paint::DisplayItem::StrokeLine {
                    from: (2.0, 5.0),
                    to: (8.0, 5.0),
                    width: 2.0,
                    color: color(255, 0),
                },
                paint::DisplayItem::FillRect {
                    rect: paint::Rect {
                        x: 0.0,
                        y: 0.0,
                        width: 10.0,
                        height: 10.0,
                    },
                    color: color(0, 255),
                },
            ],
        };
        let frame = Compositor::new(10, 10).compose_paint(&list);
        let offset = ((5 * frame.width + 5) * 4) as usize;
        assert_eq!(frame.pixels[offset..offset + 4], [0, 0, 255, 255]);
    }

    #[test]
    fn stroke_lines_scale_to_device_pixels_and_clip_at_frame_edges() {
        let list = paint::DisplayList {
            items: vec![paint::DisplayItem::StrokeLine {
                from: (1.0, 3.0),
                to: (20.0, 3.0),
                width: 1.0,
                color: paint::Color {
                    r: 255,
                    g: 0,
                    b: 0,
                    a: 255,
                },
            }],
        };
        // The line runs off the right edge of the 10x10 device frame. This
        // is the shell's path, with no fonts or images loaded.
        let frame = Compositor::new(10, 10).compose_page(
            &list,
            &FontCollection::new(None),
            &ImageStore::new(),
            2.0,
        );
        let pixel = |x: u32, y: u32| -> [u8; 4] {
            let offset = ((y * frame.width + x) * 4) as usize;
            frame.pixels[offset..offset + 4].try_into().unwrap()
        };
        // CSS y 3 is device y 6; the 2-device-pixel line covers rows 5 and 6.
        assert_eq!(pixel(5, 5), [255, 0, 0, 255]);
        assert_eq!(pixel(5, 6), [255, 0, 0, 255]);
        assert_eq!(pixel(9, 6), [255, 0, 0, 255]);
        assert_eq!(pixel(5, 9), Compositor::CLEAR_COLOR);
        assert_eq!(pixel(5, 2), Compositor::CLEAR_COLOR);
    }

    #[test]
    fn erfc_matches_known_values() {
        for (x, expected) in [
            (0.0, 1.0),
            (1.0, 0.157_299_2),
            (-1.0, 1.842_700_8),
            (3.0, 0.000_022),
        ] {
            assert!((erfc(x) - expected).abs() < 1e-5, "erfc({x}) = {}", erfc(x));
        }
    }

    #[test]
    fn translucent_fills_blend_over_the_frame() {
        let frame = Compositor::new(1, 1).compose(&[DisplayItem::FillRect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
            rgba: [0, 0, 0, 128],
        }]);
        assert_eq!(&frame.pixels[..], [127, 127, 127, 255]);
    }

    /// Draws `text` the way the compositor did before glyph masks were
    /// cached: rasterizing every glyph outline in place.
    fn draw_uncached(
        frame: &mut Canvas,
        font: &OutlineFont,
        size: f32,
        x: f32,
        baseline: f32,
        text: &str,
    ) {
        use ab_glyph::{Font, ScaleFont};
        let compositor = Compositor::new(frame.width, frame.height);
        let scaled = font.font().as_scaled(font.px_scale(size));
        let mut caret = x;
        for character in text.chars() {
            let id = scaled.glyph_id(character);
            let glyph = id
                .with_scale_and_position(scaled.scale(), ab_glyph::point(caret.round(), baseline));
            caret += scaled.h_advance(id);
            let Some(outline) = font.font().outline_glyph(glyph) else {
                continue;
            };
            let bounds = outline.px_bounds();
            outline.draw(|gx, gy, coverage| {
                let px = bounds.min.x as i64 + i64::from(gx);
                let py = bounds.min.y as i64 + i64::from(gy);
                let alpha = (coverage.clamp(0.0, 1.0) * 255.0).round() as u8;
                if px >= 0 && py >= 0 && alpha > 0 {
                    compositor.put_pixel(frame, px as u32, py as u32, [0, 0, 0, alpha]);
                }
            });
        }
    }

    #[test]
    fn cached_glyphs_match_direct_rasterization_and_are_reused() {
        let Some(font) = crate::fonts::tests::system_font() else {
            return;
        };
        let text = |x: f32| paint::DisplayItem::Text {
            snap_glyphs: true,
            synthetic_bold: false,
            synthetic_italic: false,
            x,
            baseline: 24.0,
            font_size: 15.0,
            letter_spacing: 0.0,
            font: paint::FontId::DEFAULT,
            text: "Hello, glyphs".into(),
            color: color(0, 0, 0, 255),
            clip: None,
        };
        let list = paint::DisplayList {
            items: vec![text(3.0)],
        };
        let compositor = Compositor::new(140, 32);
        let first = compositor.compose_paint_with_font(&list, &font, 1.0);
        let mut expected = Canvas::new(140, 32, Compositor::CLEAR_COLOR, (0, 0));
        draw_uncached(&mut expected, &font, 15.0, 3.0, 24.0, "Hello, glyphs");
        assert!(inked(&first) > 0);
        assert_eq!(
            first.pixels, expected.pixels,
            "cached masks change snapped text"
        );

        // A second frame draws the same pixels without rasterizing again.
        let cached = font.glyph_cache().len();
        assert!(cached > 0);
        assert_eq!(compositor.compose_paint_with_font(&list, &font, 1.0), first);
        assert_eq!(font.glyph_cache().len(), cached);

        // Runs starting off the left and top edges are clipped, not drawn
        // at wrapped-around offsets.
        let off_edge = paint::DisplayList {
            items: vec![text(-40.0)],
        };
        let frame = Compositor::new(140, 10).compose_paint_with_font(&off_edge, &font, 1.0);
        assert_eq!(frame.width * frame.height * 4, frame.pixels.len() as u32);
    }

    #[test]
    fn opaque_destination_blend_matches_the_general_formula() {
        for alpha in 0..=255_u32 {
            for (source, destination) in [(0, 255), (255, 0), (17, 200), (128, 128), (250, 3)] {
                let mut pixel = [destination, destination, destination, 255];
                blend_pixel(&mut pixel, [source, source, source, alpha as u8]);
                let destination_alpha = 255 * (255 - alpha) / 255;
                let out_alpha = alpha + destination_alpha;
                let expected = ((u32::from(source) * alpha
                    + u32::from(destination) * destination_alpha)
                    / out_alpha) as u8;
                assert_eq!(pixel, [expected, expected, expected, out_alpha as u8]);
            }
        }
    }

    #[test]
    fn canvas_fills_stay_inside_the_clip_and_frame() {
        let mut canvas = Canvas::new(6, 4, [0, 0, 0, 0], (0, 0));
        canvas.clip = Some(PixelBounds {
            left: 1,
            top: 1,
            right: 5,
            bottom: 3,
        });
        canvas.fill([0, 0, 100, 100], [255, 0, 0, 255]);
        canvas.fill([3, 0, 100, 100], [0, 0, 255, 128]);
        for y in 0..4 {
            for x in 0..6 {
                let expected = match (x, y) {
                    (1..5, 1..3) if x >= 3 => [127, 0, 128, 255],
                    (1..5, 1..3) => [255, 0, 0, 255],
                    _ => [0, 0, 0, 0],
                };
                assert_eq!(canvas.pixel(x, y), expected, "pixel ({x}, {y})");
            }
        }
    }
}

#[cfg(test)]
mod image_tests {
    use super::*;
    use crate::images::tests::png;

    fn key(name: &str) -> paint::ImageKey {
        paint::ImageKey::Src(name.into())
    }

    fn image_item(name: &str, x: f32, y: f32, width: f32, height: f32) -> paint::DisplayItem {
        paint::DisplayItem::Image {
            rect: paint::Rect {
                x,
                y,
                width,
                height,
            },
            image: key(name),
            fit: paint::ObjectFit::Fill,
            position: (
                layout::LengthPercentage::Percent(50.0),
                layout::LengthPercentage::Percent(50.0),
            ),
        }
    }

    fn pixel(frame: &Frame, x: u32, y: u32) -> [u8; 4] {
        let offset = ((y * frame.width + x) * 4) as usize;
        frame.pixels[offset..offset + 4].try_into().unwrap()
    }

    #[test]
    fn images_are_stretched_over_their_rect_at_device_scale() {
        let mut images = ImageStore::new();
        images.insert_encoded(key("red.png"), &png(1, 1, [255, 0, 0, 255]));
        let list = paint::DisplayList {
            items: vec![image_item("red.png", 1.0, 1.0, 2.0, 1.0)],
        };
        let frame =
            Compositor::new(8, 8).compose_page(&list, &FontCollection::default(), &images, 2.0);
        let red = frame
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| **pixel == [255, 0, 0, 255])
            .count();
        assert_eq!(red, 4 * 2);
        assert_eq!(pixel(&frame, 2, 2), [255, 0, 0, 255]);
        assert_eq!(pixel(&frame, 1, 1), Compositor::CLEAR_COLOR);
    }

    #[test]
    fn object_fit_cover_crops_and_contain_letterboxes() {
        let mut images = ImageStore::new();
        // A 4x2 picture in an 4x4 box.
        images.insert_encoded(key("wide.png"), &png(4, 2, [0, 255, 0, 255]));
        let item = |fit| paint::DisplayItem::Image {
            rect: paint::Rect {
                x: 0.0,
                y: 0.0,
                width: 4.0,
                height: 4.0,
            },
            image: key("wide.png"),
            fit,
            position: (
                layout::LengthPercentage::Percent(50.0),
                layout::LengthPercentage::Percent(50.0),
            ),
        };
        let draw = |fit| {
            let list = paint::DisplayList {
                items: vec![item(fit)],
            };
            Compositor::new(8, 8).compose_page(&list, &FontCollection::default(), &images, 1.0)
        };
        let covered = draw(paint::ObjectFit::Cover);
        assert_eq!(pixel(&covered, 0, 0), [0, 255, 0, 255]);
        assert_eq!(pixel(&covered, 3, 3), [0, 255, 0, 255]);
        assert_eq!(
            pixel(&covered, 4, 0),
            Compositor::CLEAR_COLOR,
            "clipped to the box"
        );
        let contained = draw(paint::ObjectFit::Contain);
        assert_eq!(
            pixel(&contained, 0, 0),
            Compositor::CLEAR_COLOR,
            "letterbox"
        );
        assert_eq!(pixel(&contained, 0, 1), [0, 255, 0, 255]);
        assert_eq!(pixel(&contained, 3, 2), [0, 255, 0, 255]);
        assert_eq!(
            pixel(&contained, 0, 3),
            Compositor::CLEAR_COLOR,
            "letterbox"
        );
    }

    #[test]
    fn translucent_images_blend_and_missing_images_draw_nothing() {
        let mut images = ImageStore::new();
        images.insert_encoded(key("veil.png"), &png(2, 2, [0, 0, 0, 128]));
        let list = paint::DisplayList {
            items: vec![
                image_item("veil.png", 0.0, 0.0, 2.0, 2.0),
                image_item("missing.png", 2.0, 0.0, 2.0, 2.0),
            ],
        };
        let frame =
            Compositor::new(4, 2).compose_page(&list, &FontCollection::default(), &images, 1.0);
        assert_eq!(pixel(&frame, 0, 0), [127, 127, 127, 255]);
        assert_eq!(pixel(&frame, 3, 1), Compositor::CLEAR_COLOR);
    }

    #[test]
    fn background_images_tile_from_a_sprite_offset_and_stop_where_they_do_not_repeat() {
        // A 2x4 sprite: top half red, bottom half blue. Positioned at -2px
        // vertically, the visible tile row is the blue half, repeating
        // across but not down.
        let sprite = image::RgbaImage::from_fn(2, 4, |_, row| {
            image::Rgba(if row < 2 {
                [255, 0, 0, 255]
            } else {
                [0, 0, 255, 255]
            })
        });
        let mut bytes = std::io::Cursor::new(Vec::new());
        sprite
            .write_to(&mut bytes, image::ImageFormat::Png)
            .expect("PNG encodes");
        let sprite = bytes.into_inner();
        let mut images = ImageStore::new();
        images.insert_encoded(key("sprite.png"), &sprite);
        let item = paint::DisplayItem::BackgroundImage {
            rect: paint::Rect {
                x: 0.0,
                y: 0.0,
                width: 6.0,
                height: 4.0,
            },
            radii: paint::CornerRadii::default(),
            tile: paint::Rect {
                x: 0.0,
                y: -2.0,
                width: 2.0,
                height: 4.0,
            },
            repeat_x: true,
            repeat_y: false,
            image: key("sprite.png"),
        };
        let list = paint::DisplayList { items: vec![item] };
        let frame =
            Compositor::new(6, 4).compose_page(&list, &FontCollection::default(), &images, 1.0);
        for x in 0..6 {
            assert_eq!(pixel(&frame, x, 0), [0, 0, 255, 255], "x {x}");
            assert_eq!(pixel(&frame, x, 1), [0, 0, 255, 255], "x {x}");
            assert_eq!(pixel(&frame, x, 2), [255, 255, 255, 255], "x {x}");
        }
        // Missing pictures draw nothing.
        let missing = Compositor::new(6, 4).compose_page(
            &list,
            &FontCollection::default(),
            &ImageStore::new(),
            1.0,
        );
        assert_eq!(pixel(&missing, 0, 0), [255, 255, 255, 255]);
    }

    #[test]
    fn partly_offscreen_images_are_clipped() {
        let mut images = ImageStore::new();
        images.insert_encoded(key("a.png"), &png(4, 4, [0, 0, 255, 255]));
        let list = paint::DisplayList {
            items: vec![image_item("a.png", -2.0, -2.0, 4.0, 4.0)],
        };
        let frame =
            Compositor::new(4, 4).compose_page(&list, &FontCollection::default(), &images, 1.0);
        assert_eq!(pixel(&frame, 0, 0), [0, 0, 255, 255]);
        assert_eq!(pixel(&frame, 1, 1), [0, 0, 255, 255]);
        assert_eq!(pixel(&frame, 2, 2), Compositor::CLEAR_COLOR);
    }

    #[test]
    fn compose_page_without_a_font_matches_compose_paint_for_text_and_fills() {
        let list = paint::DisplayList {
            items: vec![
                paint::DisplayItem::FillRect {
                    rect: paint::Rect {
                        x: 0.0,
                        y: 0.0,
                        width: 5.0,
                        height: 3.0,
                    },
                    color: paint::Color {
                        r: 9,
                        g: 9,
                        b: 9,
                        a: 255,
                    },
                },
                paint::DisplayItem::Text {
                    snap_glyphs: false,
                    synthetic_bold: false,
                    synthetic_italic: false,
                    x: 1.2,
                    baseline: 9.4,
                    font_size: 10.0,
                    letter_spacing: 0.0,
                    font: paint::FontId::DEFAULT,
                    text: "HI".into(),
                    color: paint::Color {
                        r: 0,
                        g: 0,
                        b: 0,
                        a: 255,
                    },
                    clip: None,
                },
            ],
        };
        let compositor = Compositor::new(16, 12);
        assert_eq!(
            compositor.compose_page(&list, &FontCollection::default(), &ImageStore::new(), 1.0),
            compositor.compose_paint(&list)
        );
    }

    /// A grey background wider than the clip, then "HHHH" clipped to
    /// `0..12` x `0..16` CSS pixels.
    fn clipped_text_list(clip: Option<paint::Rect>) -> paint::DisplayList {
        paint::DisplayList {
            items: vec![
                paint::DisplayItem::FillRect {
                    rect: paint::Rect {
                        x: 0.0,
                        y: 0.0,
                        width: 40.0,
                        height: 16.0,
                    },
                    color: paint::Color {
                        r: 200,
                        g: 200,
                        b: 200,
                        a: 255,
                    },
                },
                paint::DisplayItem::Text {
                    snap_glyphs: false,
                    synthetic_bold: false,
                    synthetic_italic: false,
                    x: 0.0,
                    baseline: 12.0,
                    font_size: 12.0,
                    letter_spacing: 0.0,
                    font: paint::FontId::DEFAULT,
                    text: "HHHH".into(),
                    color: paint::Color {
                        r: 0,
                        g: 0,
                        b: 0,
                        a: 255,
                    },
                    clip,
                },
            ],
        }
    }

    const TEXT_CLIP: paint::Rect = paint::Rect {
        x: 0.0,
        y: 0.0,
        width: 12.0,
        height: 16.0,
    };

    /// Checks a clipped frame against an unclipped one at `scale`: outside
    /// the clip only the background remains; inside, both frames match.
    fn assert_clipped(unclipped: &Frame, clipped: &Frame, scale: u32) {
        let edge = TEXT_CLIP.right() as u32 * scale;
        let grey = [200, 200, 200, 255];
        let ink_past_edge = (edge..40 * scale)
            .flat_map(|x| (0..16 * scale).map(move |y| (x, y)))
            .any(|(x, y)| pixel(unclipped, x, y) != grey);
        assert!(ink_past_edge, "the unclipped text reaches past the clip");
        for y in 0..16 * scale {
            for x in 0..40 * scale {
                if x < edge {
                    assert_eq!(pixel(clipped, x, y), pixel(unclipped, x, y), "({x}, {y})");
                } else {
                    assert_eq!(pixel(clipped, x, y), grey, "({x}, {y})");
                }
            }
        }
        let ink_inside = (0..edge)
            .flat_map(|x| (0..16 * scale).map(move |y| (x, y)))
            .any(|(x, y)| pixel(clipped, x, y) != grey);
        assert!(ink_inside, "text inside the clip is drawn");
    }

    #[test]
    fn clipped_text_paints_nothing_outside_its_clip() {
        let compose = |clip| {
            Compositor::new(80, 32).compose_page(
                &clipped_text_list(clip),
                &FontCollection::default(),
                &ImageStore::new(),
                2.0,
            )
        };
        assert_clipped(&compose(None), &compose(Some(TEXT_CLIP)), 2);
    }

    #[test]
    fn clipped_outline_text_paints_nothing_outside_its_clip() {
        let Some(font) = crate::fonts::tests::system_font() else {
            return;
        };
        let compose = |clip| {
            Compositor::new(80, 32).compose_paint_with_font(&clipped_text_list(clip), &font, 2.0)
        };
        assert_clipped(&compose(None), &compose(Some(TEXT_CLIP)), 2);
    }
}

#[cfg(test)]
mod strip_tests {
    use super::*;
    use crate::images::tests::png;

    fn rect(x: f32, y: f32, width: f32, height: f32) -> paint::Rect {
        paint::Rect {
            x,
            y,
            width,
            height,
        }
    }

    fn color(r: u8, g: u8, b: u8, a: u8) -> paint::Color {
        paint::Color { r, g, b, a }
    }

    fn text(x: f32, baseline: f32, font_size: f32, italic: bool) -> paint::DisplayItem {
        paint::DisplayItem::Text {
            snap_glyphs: false,
            synthetic_bold: italic,
            synthetic_italic: italic,
            x,
            baseline,
            font_size,
            letter_spacing: 0.4,
            font: paint::FontId::DEFAULT,
            text: "Strips & seams".into(),
            color: color(20, 30, 40, 255),
            clip: None,
        }
    }

    /// A document about 1700 CSS pixels tall that uses every kind of item
    /// strips may draw, at positions that fall on strip boundaries and on
    /// half device pixels at fractional scales.
    fn tall_list() -> paint::DisplayList {
        let radii = paint::CornerRadii {
            top_left: paint::CornerRadius {
                horizontal: 14.0,
                vertical: 9.0,
            },
            bottom_right: paint::CornerRadius {
                horizontal: 6.0,
                vertical: 6.0,
            },
            ..paint::CornerRadii::default()
        };
        let mut items = vec![paint::DisplayItem::FillRect {
            rect: rect(0.0, 0.0, 200.0, 1700.0),
            color: color(250, 248, 240, 255),
        }];
        for row in 0..42 {
            let y = row as f32 * 40.4 + 3.2;
            items.push(paint::DisplayItem::BoxShadow {
                rect: rect(12.0, y, 150.0, 30.0),
                radii,
                blur: 6.0,
                color: color(0, 0, 0, 90),
            });
            items.push(paint::DisplayItem::FillRoundedRect {
                rect: rect(12.0, y, 150.0, 30.0),
                radii,
                color: color(40, (row * 6) as u8, 200, 230),
            });
            items.push(text(16.0, y + 20.6, 13.0 + (row % 5) as f32, row % 3 == 0));
            items.push(paint::DisplayItem::StrokeLine {
                from: (170.0, y),
                to: (196.0, y + 44.0),
                width: 1.5,
                color: color(200, 0, 0, 255),
            });
        }
        items.push(paint::DisplayItem::LinearGradient {
            rect: rect(100.0, 180.0, 90.0, 700.0),
            radii,
            tile: rect(100.0, 180.0, 90.0, 700.0),
            repeat_x: false,
            repeat_y: false,
            start: (100.0, 180.0),
            end: (190.0, 880.0),
            stops: vec![
                paint::GradientStop {
                    offset: 0.0,
                    color: color(255, 255, 0, 160),
                },
                paint::GradientStop {
                    offset: 1.0,
                    color: color(0, 255, 255, 40),
                },
            ],
            shape: paint::GradientShape::Linear,
        });
        items.push(paint::DisplayItem::Image {
            rect: rect(20.0, 480.0, 64.0, 90.0),
            image: paint::ImageKey::Src("dot".into()),
            fit: paint::ObjectFit::Fill,
            position: (
                layout::LengthPercentage::Percent(50.0),
                layout::LengthPercentage::Percent(50.0),
            ),
        });
        // A clipped, half-transparent group and a rotated one, each
        // crossing several strips.
        items.push(paint::DisplayItem::Clip {
            rect: Some(rect(5.0, 300.5, 180.0, 900.0)),
        });
        items.push(paint::DisplayItem::BeginLayer {
            opacity: 0.6,
            filter: Default::default(),
            transform: None,
        });
        items.push(paint::DisplayItem::FillRoundedRect {
            rect: rect(0.0, 250.0, 120.0, 1000.0),
            radii,
            color: color(0, 120, 0, 255),
        });
        items.push(text(8.0, 640.2, 22.0, false));
        items.push(paint::DisplayItem::BeginLayer {
            opacity: 0.8,
            filter: Default::default(),
            transform: Some(paint::Affine {
                a: 0.9,
                b: 0.3,
                c: -0.3,
                d: 0.9,
                e: 60.0,
                f: 40.0,
            }),
        });
        items.push(paint::DisplayItem::FillRect {
            rect: rect(30.0, 500.0, 80.0, 420.0),
            color: color(120, 0, 120, 255),
        });
        items.push(text(34.0, 700.0, 18.0, true));
        items.push(paint::DisplayItem::EndLayer);
        items.push(paint::DisplayItem::EndLayer);
        items.push(paint::DisplayItem::Clip { rect: None });
        items.push(text(4.0, 1690.0, 30.0, false));
        paint::DisplayList { items }
    }

    fn images() -> ImageStore {
        let mut images = ImageStore::new();
        assert!(images.insert_encoded(
            paint::ImageKey::Src("dot".into()),
            &png(8, 8, [10, 200, 90, 200])
        ));
        images
    }

    #[test]
    fn tall_frames_drawn_in_strips_match_frames_drawn_whole() {
        let list = tall_list();
        let images = images();
        // The bitmap font always; an outline font too where the system has
        // one.
        let mut collections = vec![FontCollection::new(None)];
        if let Some(font) = crate::fonts::tests::system_font() {
            collections.push(FontCollection::new(Some(font)));
        }
        for fonts in collections {
            for scale in [1.0_f32, 1.25, 1.5, 2.0] {
                let compositor = Compositor::new((200.0 * scale) as u32, (1700.0 * scale) as u32);
                assert!(compositor.height >= 2 * STRIP_ROWS);
                let whole = compositor.compose_whole(
                    &list,
                    FontChoice::Collection(&fonts),
                    Some(&images),
                    scale,
                );
                let strips = compositor.compose_page(&list, &fonts, &images, scale);
                assert_eq!((strips.width, strips.height), (whole.width, whole.height));
                assert!(
                    strips.pixels == whole.pixels,
                    "strips differ from the whole frame at scale {scale}"
                );
                // The scene is not blank, so the comparison means something.
                assert!(whole.pixels.chunks(4).any(|pixel| pixel != [255; 4]));
            }
        }
    }

    #[test]
    fn frames_with_a_backdrop_blur_are_drawn_whole() {
        let mut list = tall_list();
        assert!(strips_are_independent(&list.items));
        list.items.push(paint::DisplayItem::BackdropBlur {
            rect: rect(0.0, 240.0, 200.0, 40.0),
            blur: 8.0,
        });
        assert!(!strips_are_independent(&list.items));
        // The blur box spans the first strip boundary; it still reads the
        // pixels on both sides of it.
        let fonts = FontCollection::new(None);
        let compositor = Compositor::new(200, 1700);
        let blurred = compositor.compose_page(&list, &fonts, &images(), 1.0);
        let whole =
            compositor.compose_whole(&list, FontChoice::Collection(&fonts), Some(&images()), 1.0);
        assert!(blurred.pixels == whole.pixels);
    }

    #[test]
    fn culling_keeps_items_near_a_strip_and_drops_distant_ones() {
        let strip = rect(0.0, 256.0, 100.0, 256.0);
        assert!(reaches(rect(0.0, 300.0, 10.0, 10.0), strip));
        // Bounds are grown by their own size, so close neighbors stay.
        assert!(reaches(rect(0.0, 240.0, 10.0, 10.0), strip));
        assert!(!reaches(rect(0.0, 0.0, 10.0, 10.0), strip));
        assert!(!reaches(rect(0.0, 900.0, 10.0, 10.0), strip));
        assert!(reaches(rect(0.0, f32::NAN, 10.0, 10.0), strip));
    }
}
