//! Placeholders for embedded media (`<video>`, `<iframe>`, `<embed>`).
//!
//! The browser decodes no video and loads no nested documents, so a media box
//! paints a stand-in: a dark backdrop (under the poster image, when there is
//! one), a play button, and for `controls` a control bar. Frames that do not
//! point at a known video host paint nothing.

use layout::Embed;

use crate::{Color, CornerRadii, CornerRadius, DisplayItem, Rect};

/// The backdrop of a video player: near-black, like the letterbox bars.
const BACKDROP: Color = rgba(0x0f, 0x0f, 0x0f, 255);
/// The play button's disc.
const BUTTON: Color = rgba(0x00, 0x00, 0x00, 160);
/// The control bar's translucent background.
const BAR: Color = rgba(0x00, 0x00, 0x00, 140);
/// The play triangle and control glyphs.
const GLYPH: Color = rgba(0xff, 0xff, 0xff, 240);

/// The control bar's height in CSS pixels.
const BAR_HEIGHT: f32 = 32.0;

const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
    Color { r, g, b, a }
}

/// Items painted before the poster image: the player backdrop.
pub(crate) fn backdrop_items(rect: Rect, embed: Embed) -> Vec<DisplayItem> {
    match embed {
        Embed::Video { .. } | Embed::Frame { video_host: true } => {
            vec![DisplayItem::FillRect {
                rect,
                color: BACKDROP,
            }]
        }
        Embed::Frame { video_host: false } => Vec::new(),
    }
}

/// Items painted over the poster image: the play button and control bar.
pub(crate) fn overlay_items(rect: Rect, embed: Embed) -> Vec<DisplayItem> {
    let mut items = Vec::new();
    match embed {
        Embed::Video { controls, autoplay } => {
            // An autoplaying video (a background video) shows its first
            // frame, never a play button.
            if !autoplay {
                play_button(&mut items, rect);
            }
            if controls {
                control_bar(&mut items, rect);
            }
        }
        Embed::Frame { video_host: true } => play_button(&mut items, rect),
        Embed::Frame { video_host: false } => {}
    }
    items
}

/// A right-pointing triangle with its bounding box at `(x, y)` sized
/// `width` x `height`, drawn as one-pixel scanlines.
fn triangle(items: &mut Vec<DisplayItem>, x: f32, y: f32, width: f32, height: f32, color: Color) {
    let rows = height.ceil().max(1.0) as u32;
    let row_height = height / rows as f32;
    for row in 0..rows {
        let middle = (row as f32 + 0.5) / rows as f32;
        let span = width * (1.0 - (2.0 * middle - 1.0).abs());
        if span > 0.0 {
            items.push(DisplayItem::FillRect {
                rect: Rect {
                    x,
                    y: y + row as f32 * row_height,
                    width: span,
                    height: row_height,
                },
                color,
            });
        }
    }
}

/// A disc with a play triangle, centered in `rect` and sized to fit.
fn play_button(items: &mut Vec<DisplayItem>, rect: Rect) {
    let diameter = (rect.width.min(rect.height) * 0.3).clamp(0.0, 72.0);
    if diameter < 12.0 {
        return;
    }
    let (cx, cy) = (rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
    let radius = diameter / 2.0;
    items.push(DisplayItem::FillRoundedRect {
        rect: Rect {
            x: cx - radius,
            y: cy - radius,
            width: diameter,
            height: diameter,
        },
        radii: CornerRadii::from_array(
            [CornerRadius {
                horizontal: radius,
                vertical: radius,
            }; 4],
        ),
        color: BUTTON,
    });
    let height = diameter * 0.45;
    let width = height * 0.87;
    // The triangle's centroid, not its bounding box, sits at the center.
    triangle(
        items,
        cx - width / 3.0,
        cy - height / 2.0,
        width,
        height,
        GLYPH,
    );
}

/// A translucent bar along the bottom edge with a small play glyph and a
/// progress track, when the box is big enough.
fn control_bar(items: &mut Vec<DisplayItem>, rect: Rect) {
    if rect.height < BAR_HEIGHT * 2.0 || rect.width < 120.0 {
        return;
    }
    let bar = Rect {
        x: rect.x,
        y: rect.bottom() - BAR_HEIGHT,
        width: rect.width,
        height: BAR_HEIGHT,
    };
    items.push(DisplayItem::FillRect {
        rect: bar,
        color: BAR,
    });
    triangle(items, bar.x + 12.0, bar.y + 10.0, 10.0, 12.0, GLYPH);
    items.push(DisplayItem::FillRect {
        rect: Rect {
            x: bar.x + 36.0,
            y: bar.y + BAR_HEIGHT / 2.0 - 1.5,
            width: (bar.width - 36.0 - 12.0).max(0.0),
            height: 3.0,
        },
        color: rgba(0xff, 0xff, 0xff, 90),
    });
}
