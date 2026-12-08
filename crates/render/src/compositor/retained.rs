//! A compositor that keeps its last frame and redraws only what changed.
//!
//! The page is tracked in horizontal bands [`BAND_HEIGHT`] device pixels
//! tall, positioned in document coordinates so they stay put while the
//! viewport scrolls. Each band gets a fingerprint of the paint items that
//! can touch it. The next frame shifts the retained pixels by the scroll
//! distance, then redraws only bands whose fingerprint changed or that
//! scrolled into view. Everything else is reused as is.

use std::collections::HashMap;
use std::fmt::{self, Debug, Write as _};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;

use super::{
    Canvas, Compositor, FontChoice, PixelBounds, list_bounds, matching_end, translate_item,
};
use crate::{FontCollection, Frame, ImageStore};

/// Height, in device pixels, of the bands a retained frame is tracked and
/// redrawn in.
const BAND_HEIGHT: i64 = 64;

/// Coordinates are compared at this fraction of a CSS pixel, so float
/// noise from scrolling (`(y - scroll) + scroll`) does not look like a
/// change. Differences below it move edges by under 1/255 of a pixel.
const QUANTUM: f32 = 1024.0;

/// Extra device pixels above and below each item's bounds that count as
/// touched, covering anti-aliased and rounded edges.
const ROW_MARGIN: i64 = 2;

/// What the last [`RetainedCompositor::compose_page`] call drew.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Redraw {
    /// Whether the whole frame was drawn from scratch.
    pub full: bool,
    /// Device-pixel rows reused from the previous frame by moving them for
    /// scrolling; positive when the page scrolled down. Zero for a full
    /// redraw.
    pub shifted_rows: i64,
    /// Device-pixel rows drawn this frame, the full height for a full
    /// redraw.
    pub redrawn_rows: u32,
}

/// A software compositor that keeps its last frame between calls and
/// redraws only the bands of it whose paint items changed, after moving
/// the rest for scrolling.
///
/// Draws the same pixels as [`Compositor::compose_page`] for the same list,
/// fonts, images, and scale; use it in place of a new [`Compositor`] each
/// frame for a page that scrolls or changes a little at a time. Make a new
/// one when the viewport size changes.
///
/// Limitations, each falling back to a full redraw or a larger redraw
/// rather than a wrong picture:
/// - A list with a [`paint::DisplayItem::BackdropBlur`] is always drawn in
///   full, since the blur reads pixels around it.
/// - Scroll offsets that are not whole device pixels redraw in full.
/// - Items that stay at the same viewport position while the page scrolls
///   (the root canvas fill, `position: fixed` boxes, layer transforms) are
///   redrawn on every scroll step in the bands they cover.
/// - Changes to a picture behind an [`ImageKey`](paint::ImageKey) are noticed
///   only when its size changes; call [`RetainedCompositor::invalidate`]
///   after replacing an image with another of the same size.
#[derive(Debug)]
pub struct RetainedCompositor {
    width: u32,
    height: u32,
    frame: Frame,
    /// What the retained frame shows; `None` forces a full redraw.
    state: Option<State>,
    last: Redraw,
}

/// The fingerprints of the retained frame and where it was scrolled to.
#[derive(Debug)]
struct State {
    scale_bits: u32,
    /// The device-pixel row of the document at the frame's top row.
    scroll: i64,
    /// Fingerprints of the bands visible in the frame, by band index in
    /// document coordinates.
    bands: HashMap<i64, u64>,
}

/// One top-level paint step: a single item, a clip change, or a whole
/// layer group.
struct Unit {
    range: Range<usize>,
    /// Viewport device rows it can touch, `start..end`; `None` when it
    /// paints nothing (clips, empty layers).
    rows: Option<(i64, i64)>,
    /// The top-level clip in effect for it, in viewport CSS pixels.
    clip: Option<paint::Rect>,
    is_clip: bool,
}

impl RetainedCompositor {
    /// Creates a retained compositor for a `width` by `height` device-pixel
    /// viewport. The first frame is drawn in full.
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            frame: Frame {
                width,
                height,
                pixels: Vec::new(),
            },
            state: None,
            last: Redraw::default(),
        }
    }

    /// Forgets the retained frame so the next one is drawn in full; call it
    /// when something the display list does not show changed, such as a
    /// replaced image of the same size.
    pub fn invalidate(&mut self) {
        self.state = None;
    }

    /// What the last [`Self::compose_page`] drew, for measuring and tests.
    pub fn last_redraw(&self) -> Redraw {
        self.last
    }

    /// Draws `list`, painted for a viewport scrolled down by `scroll_y` CSS
    /// pixels (as `paint::paint_document_scrolled` makes it), at `scale`
    /// device pixels per CSS pixel, and returns the frame.
    ///
    /// The result matches [`Compositor::compose_page`] with the same
    /// arguments. Pass the same `scroll_y` that the list was painted with;
    /// it is how bands are matched between frames.
    pub fn compose_page(
        &mut self,
        list: &paint::DisplayList,
        fonts: &FontCollection,
        images: &ImageStore,
        scale: f32,
        scroll_y: f32,
    ) -> &Frame {
        let compositor = Compositor::new(self.width, self.height);
        let choice = FontChoice::Collection(fonts);
        let items = &list.items;
        let scroll_device = scroll_y * scale;
        let scroll = scroll_device.round() as i64;
        let height = i64::from(self.height);
        let units = units(items, scale);
        let bands = band_hashes(
            items, &units, scroll_y, scale, scroll, height, fonts, images,
        );
        let previous = self.state.take().filter(|state| {
            state.scale_bits == scale.to_bits()
                && (scroll_device - scroll as f32).abs() < 1e-3
                && (scroll - state.scroll).abs() < height
                && self.frame.pixels.len() == self.width as usize * self.height as usize * 4
                && !items
                    .iter()
                    .any(|item| matches!(item, paint::DisplayItem::BackdropBlur { .. }))
        });
        self.last = match previous {
            Some(previous) if self.width > 0 => self.redraw_changed(
                &compositor,
                items,
                &units,
                &bands,
                &previous,
                scroll,
                choice,
                images,
                scale,
            ),
            _ => {
                let mut canvas =
                    Canvas::new(self.width, self.height, Compositor::CLEAR_COLOR, (0, 0));
                compositor.draw_items(&mut canvas, items, choice, Some(images), scale);
                self.frame = canvas.into_frame();
                Redraw {
                    full: true,
                    shifted_rows: 0,
                    redrawn_rows: self.height,
                }
            }
        };
        log::trace!("retained frame at scroll {scroll}: {:?}", self.last);
        self.state = Some(State {
            scale_bits: scale.to_bits(),
            scroll,
            bands,
        });
        &self.frame
    }

    /// Moves the retained frame from `previous.scroll` to `scroll` and
    /// redraws the bands that changed or came into view.
    #[allow(clippy::too_many_arguments)]
    fn redraw_changed(
        &mut self,
        compositor: &Compositor,
        items: &[paint::DisplayItem],
        units: &[Unit],
        bands: &HashMap<i64, u64>,
        previous: &State,
        scroll: i64,
        choice: FontChoice<'_>,
        images: &ImageStore,
        scale: f32,
    ) -> Redraw {
        let height = i64::from(self.height);
        let stride = self.width as usize * 4;
        let shift = scroll - previous.scroll;
        let moved = shift.unsigned_abs() as usize * stride;
        if shift > 0 {
            self.frame.pixels.copy_within(moved.., 0);
        } else if shift < 0 {
            let length = self.frame.pixels.len();
            self.frame.pixels.copy_within(..length - moved, moved);
        }

        // Viewport rows to redraw, merged into runs.
        let mut runs: Vec<(i64, i64)> = Vec::new();
        let (first, last) = visible_bands(scroll, height);
        for band in first..=last {
            let top = (band * BAND_HEIGHT).max(scroll);
            let bottom = ((band + 1) * BAND_HEIGHT).min(scroll + height);
            let was_visible = top >= previous.scroll && bottom <= previous.scroll + height;
            if was_visible && previous.bands.get(&band) == bands.get(&band) {
                continue;
            }
            let (top, bottom) = (top - scroll, bottom - scroll);
            match runs.last_mut() {
                Some(run) if run.1 == top => run.1 = bottom,
                _ => runs.push((top, bottom)),
            }
        }

        let mut canvas = Canvas {
            width: self.width,
            height: self.height,
            pixels: std::mem::take(&mut self.frame.pixels),
            clip: None,
            damage: None,
            origin: (0, 0),
        };
        let mut redrawn_rows = 0;
        for &(top, bottom) in &runs {
            let area = PixelBounds {
                left: 0,
                top: top as u32,
                right: self.width,
                bottom: bottom as u32,
            };
            canvas.clip = None;
            canvas.damage = None;
            canvas.fill(
                [0, area.top, area.right, area.bottom],
                Compositor::CLEAR_COLOR,
            );
            canvas.clip = Some(area);
            canvas.damage = Some(area);
            for unit in units {
                let touches = unit
                    .rows
                    .is_some_and(|(start, end)| start < bottom && end > top);
                if unit.is_clip || touches {
                    compositor.draw_items(
                        &mut canvas,
                        &items[unit.range.clone()],
                        choice,
                        Some(images),
                        scale,
                    );
                }
            }
            redrawn_rows += (bottom - top) as u32;
        }
        self.frame.pixels = canvas.pixels;
        Redraw {
            full: false,
            shifted_rows: shift,
            redrawn_rows,
        }
    }
}

/// The first and last band index a viewport `height` rows tall shows when
/// its top row is document row `scroll`.
fn visible_bands(scroll: i64, height: i64) -> (i64, i64) {
    (
        scroll.div_euclid(BAND_HEIGHT),
        (scroll + height - 1).div_euclid(BAND_HEIGHT),
    )
}

/// Splits `items` into top-level units, each with the viewport device rows
/// it can touch.
fn units(items: &[paint::DisplayItem], scale: f32) -> Vec<Unit> {
    let mut units = Vec::new();
    let mut clip = None;
    let mut index = 0;
    while index < items.len() {
        let start = index;
        match &items[index] {
            paint::DisplayItem::BeginLayer { .. } => {
                index = (matching_end(items, index + 1) + 1).min(items.len());
            }
            paint::DisplayItem::Clip { rect } => {
                clip = *rect;
                units.push(Unit {
                    range: index..index + 1,
                    rows: None,
                    clip,
                    is_clip: true,
                });
                index += 1;
                continue;
            }
            paint::DisplayItem::EndLayer => {
                // Unmatched; the compositor ignores it too.
                index += 1;
                continue;
            }
            _ => index += 1,
        }
        let rows = list_bounds(&items[start..index]).map(|bounds| {
            let (top, bottom) = (bounds.y * scale, bounds.bottom() * scale);
            if top.is_finite() && bottom.is_finite() {
                (
                    top.floor() as i64 - ROW_MARGIN,
                    bottom.ceil() as i64 + ROW_MARGIN,
                )
            } else {
                (i64::MIN / 4, i64::MAX / 4)
            }
        });
        units.push(Unit {
            range: start..index,
            rows,
            clip,
            is_clip: false,
        });
    }
    units
}

/// Fingerprints every visible band from the units that can touch it, in
/// paint order.
#[allow(clippy::too_many_arguments)]
fn band_hashes(
    items: &[paint::DisplayItem],
    units: &[Unit],
    scroll_y: f32,
    scale: f32,
    scroll: i64,
    height: i64,
    fonts: &FontCollection,
    images: &ImageStore,
) -> HashMap<i64, u64> {
    let (first, last) = visible_bands(scroll, height);
    let mut hashers: Vec<DefaultHasher> = (first..=last).map(|_| DefaultHasher::new()).collect();
    for unit in units {
        let Some((top, bottom)) = unit.rows else {
            continue;
        };
        let start = (top.saturating_add(scroll))
            .div_euclid(BAND_HEIGHT)
            .max(first);
        let end = (bottom.saturating_add(scroll) - 1)
            .div_euclid(BAND_HEIGHT)
            .min(last);
        for band in start..=end {
            // The band's document rows, in CSS pixels.
            let band_rows = (
                (band * BAND_HEIGHT) as f32 / scale,
                ((band + 1) * BAND_HEIGHT) as f32 / scale,
            );
            let hasher = &mut hashers[(band - first) as usize];
            let fingerprint = Fingerprint {
                hasher,
                scroll_y,
                fonts,
                images,
            };
            fingerprint.unit(&items[unit.range.clone()], unit.clip, band_rows);
        }
    }
    (first..=last)
        .zip(hashers)
        .map(|(band, hasher)| (band, hasher.finish()))
        .collect()
}

/// Feeds paint items into a band's hash in document coordinates.
struct Fingerprint<'a> {
    hasher: &'a mut DefaultHasher,
    scroll_y: f32,
    fonts: &'a FontCollection,
    images: &'a ImageStore,
}

impl Fingerprint<'_> {
    /// Hashes a top-level unit and the clip it is drawn under, as far as
    /// they can affect the band covering document CSS rows `band`.
    ///
    /// Rectangles that paint whole rows (fills and clips) are cut to the
    /// band, so a fill that stays put on screen while the page scrolls,
    /// such as the root canvas, matches in every band it fully covers.
    fn unit(mut self, items: &[paint::DisplayItem], clip: Option<paint::Rect>, band: (f32, f32)) {
        let clip = clip.map(|clip| clip.translate(0.0, self.scroll_y));
        self.option_rect(clip, Some(band));
        let top_level =
            matches!(items, [item] if !matches!(item, paint::DisplayItem::BeginLayer { .. }));
        for item in items {
            let item = translate_item(item, 0.0, self.scroll_y);
            self.item(&item, top_level.then_some(band));
        }
    }

    fn item(&mut self, item: &paint::DisplayItem, band: Option<(f32, f32)>) {
        use paint::DisplayItem as Item;
        std::mem::discriminant(item).hash(self.hasher);
        match item {
            Item::BackdropBlur { rect, blur } => {
                self.rect(*rect, None);
                self.number(*blur);
            }
            Item::FillRect { rect, color } => {
                self.rect(*rect, band);
                self.color(*color);
            }
            Item::FillRoundedRect { rect, radii, color } => {
                self.rect(*rect, None);
                self.debug(radii);
                self.color(*color);
            }
            Item::LinearGradient {
                rect,
                radii,
                tile,
                repeat_x,
                repeat_y,
                start,
                end,
                stops,
            } => {
                self.rect(*rect, None);
                self.debug(radii);
                self.rect(*tile, None);
                (*repeat_x, *repeat_y).hash(self.hasher);
                for number in [start.0, start.1, end.0, end.1] {
                    self.number(number);
                }
                self.debug(stops);
            }
            Item::BoxShadow {
                rect,
                radii,
                blur,
                color,
            } => {
                self.rect(*rect, None);
                self.debug(radii);
                self.number(*blur);
                self.color(*color);
            }
            Item::Text {
                snap_glyphs,
                x,
                baseline,
                font_size,
                letter_spacing,
                font,
                text,
                color,
                synthetic_bold,
                synthetic_italic,
                clip,
            } => {
                for number in [*x, *baseline, *font_size, *letter_spacing] {
                    self.number(number);
                }
                (font, text, snap_glyphs, synthetic_bold, synthetic_italic).hash(self.hasher);
                // Which face draws it, so a web font finishing loading
                // redraws the text set in it.
                self.fonts
                    .outline(*font)
                    .map(crate::OutlineFont::identity)
                    .hash(self.hasher);
                self.color(*color);
                self.option_rect(*clip, band);
            }
            Item::StrokeLine {
                from,
                to,
                width,
                color,
            } => {
                for number in [from.0, from.1, to.0, to.1, *width] {
                    self.number(number);
                }
                self.color(*color);
            }
            Item::Image {
                rect,
                image,
                fit,
                position,
            } => {
                self.rect(*rect, None);
                self.debug(image);
                self.debug(fit);
                self.debug(position);
                // Pictures decode after the first paint; a decoded one
                // has a size.
                self.images
                    .original(image)
                    .map(|bitmap| (bitmap.width, bitmap.height))
                    .hash(self.hasher);
            }
            Item::Clip { rect } => self.option_rect(*rect, None),
            Item::BeginLayer { opacity, transform } => {
                self.number(*opacity);
                transform.is_some().hash(self.hasher);
                if let Some(matrix) = transform {
                    for number in [matrix.a, matrix.b, matrix.c, matrix.d, matrix.e, matrix.f] {
                        self.number(number);
                    }
                }
            }
            Item::EndLayer => {}
        }
    }

    fn number(&mut self, value: f32) {
        ((value * QUANTUM).round() as i64).hash(self.hasher);
    }

    /// Hashes `rect`, cut to the document rows `band` when given.
    fn rect(&mut self, rect: paint::Rect, band: Option<(f32, f32)>) {
        let (top, bottom) = band.map_or((rect.y, rect.bottom()), |(start, end)| {
            (rect.y.max(start), rect.bottom().min(end))
        });
        for number in [rect.x, rect.width, top, bottom] {
            self.number(number);
        }
    }

    fn option_rect(&mut self, rect: Option<paint::Rect>, band: Option<(f32, f32)>) {
        rect.is_some().hash(self.hasher);
        if let Some(rect) = rect {
            self.rect(rect, band);
        }
    }

    fn color(&mut self, color: paint::Color) {
        [color.r, color.g, color.b, color.a].hash(self.hasher);
    }

    /// Hashes a value that does not depend on the scroll offset through
    /// its `Debug` text, without allocating.
    fn debug(&mut self, value: &impl Debug) {
        struct Writer<'a>(&'a mut DefaultHasher);
        impl fmt::Write for Writer<'_> {
            fn write_str(&mut self, text: &str) -> fmt::Result {
                self.0.write(text.as_bytes());
                Ok(())
            }
        }
        let _ = write!(Writer(self.hasher), "{value:?}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn color(r: u8, g: u8, b: u8, a: u8) -> paint::Color {
        paint::Color { r, g, b, a }
    }

    fn rect(x: f32, y: f32, width: f32, height: f32) -> paint::Rect {
        paint::Rect {
            x,
            y,
            width,
            height,
        }
    }

    fn text(x: f32, baseline: f32, text: &str, clip: Option<paint::Rect>) -> paint::DisplayItem {
        paint::DisplayItem::Text {
            snap_glyphs: true,
            synthetic_bold: false,
            synthetic_italic: false,
            x,
            baseline,
            font_size: 14.0,
            letter_spacing: 0.0,
            font: paint::FontId::DEFAULT,
            text: text.into(),
            color: color(20, 20, 40, 255),
            clip,
        }
    }

    /// A long page in document CSS pixels: rows of fills and text, rounded
    /// cards with shadows, a clipped section, and opacity and rotated
    /// layers. `highlight` recolors one row, as a hover would.
    fn document(highlight: Option<usize>) -> Vec<paint::DisplayItem> {
        let radius = paint::CornerRadius {
            horizontal: 6.0,
            vertical: 6.0,
        };
        let radii = paint::CornerRadii::from_array([radius; 4]);
        let mut items = Vec::new();
        for row in 0..40 {
            let y = row as f32 * 37.3;
            let shade = if highlight == Some(row) { 120 } else { 230 };
            items.push(paint::DisplayItem::FillRect {
                rect: rect(4.0, y, 150.0, 30.0),
                color: color(shade, 240, 250, 255),
            });
            items.push(text(8.0, y + 20.0, &format!("Row {row} text"), None));
            if row % 5 == 0 {
                items.push(paint::DisplayItem::BoxShadow {
                    rect: rect(120.0, y + 2.0, 40.0, 26.0),
                    radii,
                    blur: 4.0,
                    color: color(0, 0, 0, 90),
                });
                items.push(paint::DisplayItem::FillRoundedRect {
                    rect: rect(120.0, y + 2.0, 40.0, 26.0),
                    radii,
                    color: color(200, 80, 60, 200),
                });
            }
            if row % 9 == 4 {
                items.push(paint::DisplayItem::Clip {
                    rect: Some(rect(0.0, y, 80.0, 20.0)),
                });
                items.push(text(40.0, y + 15.0, "clipped clipped clipped", None));
                items.push(paint::DisplayItem::Clip { rect: None });
                items.push(text(
                    10.0,
                    y + 34.0,
                    "text clip",
                    Some(rect(0.0, y + 22.0, 30.0, 8.0)),
                ));
            }
            if row % 11 == 6 {
                items.push(paint::DisplayItem::BeginLayer {
                    opacity: 0.5,
                    transform: None,
                });
                items.push(paint::DisplayItem::FillRect {
                    rect: rect(60.0, y, 60.0, 40.0),
                    color: color(0, 120, 0, 255),
                });
                items.push(paint::DisplayItem::EndLayer);
                let (sin, cos) = 0.3_f32.sin_cos();
                let (cx, cy) = (100.0, y + 15.0);
                items.push(paint::DisplayItem::BeginLayer {
                    opacity: 1.0,
                    transform: Some(paint::Affine {
                        a: cos,
                        b: sin,
                        c: -sin,
                        d: cos,
                        e: cx - cos * cx + sin * cy,
                        f: cy - sin * cx - cos * cy,
                    }),
                });
                items.push(paint::DisplayItem::FillRect {
                    rect: rect(85.0, y + 5.0, 30.0, 20.0),
                    color: color(30, 30, 200, 255),
                });
                items.push(paint::DisplayItem::EndLayer);
            }
        }
        items
    }

    /// What the painter would hand the compositor for `document` scrolled
    /// by `scroll`: the viewport canvas fill, the visible items moved up,
    /// and a box fixed to the viewport.
    fn viewport_list(
        document: &[paint::DisplayItem],
        scroll: f32,
        size: (f32, f32),
    ) -> paint::DisplayList {
        let mut items = vec![paint::DisplayItem::FillRect {
            rect: rect(0.0, 0.0, size.0, size.1),
            color: color(250, 250, 245, 255),
        }];
        let mut index = 0;
        while index < document.len() {
            let end = match document[index] {
                paint::DisplayItem::BeginLayer { .. } => matching_end(document, index + 1) + 1,
                _ => index + 1,
            };
            let group = &document[index..end];
            let visible = list_bounds(group)
                .is_none_or(|bounds| bounds.bottom() > scroll && bounds.y < scroll + size.1);
            if visible {
                items.extend(group.iter().map(|item| translate_item(item, 0.0, -scroll)));
            }
            index = end;
        }
        items.push(paint::DisplayItem::FillRect {
            rect: rect(130.0, 4.0, 40.0, 12.0),
            color: color(250, 0, 0, 160),
        });
        paint::DisplayList { items }
    }

    fn assert_frames_match(retained: &Frame, full: &Frame, context: &str) {
        assert_eq!((retained.width, retained.height), (full.width, full.height));
        if let Some(index) = retained
            .pixels
            .chunks(4)
            .zip(full.pixels.chunks(4))
            .position(|(a, b)| a != b)
        {
            let (x, y) = (index as u32 % full.width, index as u32 / full.width);
            panic!(
                "{context}: pixel ({x}, {y}) is {:?}, a full redraw gives {:?}",
                &retained.pixels[index * 4..index * 4 + 4],
                &full.pixels[index * 4..index * 4 + 4],
            );
        }
    }

    #[test]
    fn retained_frames_match_full_redraws_while_scrolling_and_changing() {
        let fonts = FontCollection::new(crate::fonts::tests::system_font());
        let images = ImageStore::new();
        let plain = document(None);
        let hovered = document(Some(6));
        for scale in [1.0_f32, 1.5, 2.0] {
            let css = (180.0, 160.0);
            let (width, height) = ((css.0 * scale) as u32, (css.1 * scale) as u32);
            let mut retained = RetainedCompositor::new(width, height);
            let mut partial = 0;
            let steps: [(f32, &[paint::DisplayItem]); 10] = [
                (0.0, &plain),
                (13.0, &plain),
                (40.0, &plain),
                (40.0, &hovered),
                (41.0, &hovered),
                (41.0, &plain),
                (500.0, &plain),
                (470.0, &plain),
                (1200.0, &plain),
                (0.0, &plain),
            ];
            for (step, (raw, document)) in steps.into_iter().enumerate() {
                // The shell keeps scrolling on whole device pixels.
                let scroll = (raw * scale).round() / scale;
                let list = viewport_list(document, scroll, css);
                let full =
                    Compositor::new(width, height).compose_page(&list, &fonts, &images, scale);
                let frame = retained.compose_page(&list, &fonts, &images, scale, scroll);
                assert_frames_match(
                    frame,
                    &full,
                    &format!("scale {scale}, step {step} (scroll {scroll})"),
                );
                partial += usize::from(!retained.last_redraw().full);
            }
            // Most steps reuse the retained frame; only the first frame and
            // the jumps farther than the viewport draw everything.
            assert!(
                partial >= 6,
                "scale {scale}: only {partial} partial redraws"
            );
        }
    }

    #[test]
    fn small_scrolls_and_local_changes_redraw_only_part_of_the_frame() {
        let fonts = FontCollection::new(None);
        let images = ImageStore::new();
        let css = (180.0, 320.0);
        let mut retained = RetainedCompositor::new(180, 320);
        let mut draw = |scroll: f32, document: &[paint::DisplayItem]| {
            let list = viewport_list(document, scroll, css);
            retained.compose_page(&list, &fonts, &images, 1.0, scroll);
            retained.last_redraw()
        };
        let plain = document(None);
        assert!(draw(0.0, &plain).full);
        let unchanged = draw(0.0, &plain);
        assert_eq!((unchanged.full, unchanged.redrawn_rows), (false, 0));

        let scrolled = draw(20.0, &plain);
        assert!(!scrolled.full);
        assert_eq!(scrolled.shifted_rows, 20);
        assert!(scrolled.redrawn_rows < 320 / 2, "{scrolled:?}");

        // Recoloring one row redraws the band or two it sits in.
        let hovered = draw(20.0, &document(Some(3)));
        assert!(!hovered.full);
        assert!(hovered.redrawn_rows > 0 && hovered.redrawn_rows <= 2 * BAND_HEIGHT as u32);

        // A jump farther than the viewport redraws everything.
        assert!(draw(2000.0, &plain).full);
    }

    #[test]
    fn backdrop_blur_and_invalidate_force_full_redraws() {
        let fonts = FontCollection::new(None);
        let images = ImageStore::new();
        let mut retained = RetainedCompositor::new(100, 100);
        let mut list = viewport_list(&document(None), 0.0, (100.0, 100.0));
        retained.compose_page(&list, &fonts, &images, 1.0, 0.0);
        retained.invalidate();
        retained.compose_page(&list, &fonts, &images, 1.0, 0.0);
        assert!(retained.last_redraw().full);

        list.items.push(paint::DisplayItem::BackdropBlur {
            rect: rect(10.0, 10.0, 40.0, 40.0),
            blur: 6.0,
        });
        retained.compose_page(&list, &fonts, &images, 1.0, 0.0);
        retained.compose_page(&list, &fonts, &images, 1.0, 0.0);
        assert!(retained.last_redraw().full);
    }
}
