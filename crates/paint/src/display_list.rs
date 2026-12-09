//! Display-list commands.

use crate::{
    Affine, Color, CornerRadii, FontId, GradientStop, ImageKey, MaskComposite, ObjectFit, PaintBox,
    Rect,
};

/// The geometry of a [`DisplayItem::LinearGradient`], which despite its name
/// paints every gradient function.
///
/// Stop offsets (see [`GradientStop`]) are fractions of the gradient line
/// for [`Self::Linear`], of the horizontal radius for [`Self::Radial`], and
/// of a full turn for [`Self::Conic`]. Offsets outside 0 to 1 are allowed;
/// repeating gradients are expanded into enough stops to cover the range.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum GradientShape {
    /// A straight gradient line from the item's `start` to its `end`.
    #[default]
    Linear,
    /// An ellipse around `center`. Both are in CSS pixels relative to the
    /// tile's top-left corner; a circle has equal radii.
    Radial {
        /// The center of the gradient `(x, y)`.
        center: (f32, f32),
        /// The horizontal and vertical radius.
        radius: (f32, f32),
    },
    /// A sweep around `center`, clockwise from straight up.
    Conic {
        /// The center of the gradient `(x, y)` relative to the tile.
        center: (f32, f32),
        /// The angle in degrees, clockwise from the top, where offset 0 is.
        from_degrees: f32,
    },
}

/// One ordered drawing command. Coordinates are CSS pixels.
#[derive(Debug, Clone, PartialEq)]
pub enum DisplayItem {
    /// Blurs already-painted pixels inside a box, implementing the CSS
    /// `backdrop-filter: blur(<px>)` subset.
    BackdropBlur {
        /// Region whose existing backdrop is blurred.
        rect: Rect,
        /// Blur radius in CSS pixels.
        blur: f32,
    },
    /// Fills a rectangle with an RGBA color.
    FillRect {
        /// Rectangle to fill.
        rect: Rect,
        /// Opaque or translucent fill color.
        color: Color,
    },
    /// Fills a rectangle with elliptical corners with an RGBA color.
    ///
    /// Painted for backgrounds of boxes with a non-zero `border-radius`.
    FillRoundedRect {
        /// Bounding rectangle to fill.
        rect: Rect,
        /// Corner radii in CSS pixels, already reduced to fit `rect`.
        radii: CornerRadii,
        /// Opaque or translucent fill color.
        color: Color,
    },
    /// Fills a rectangle, optionally rounded, with gradient tiles.
    ///
    /// Painted for each gradient background layer; `shape` selects linear,
    /// radial, or conic geometry. Colors are interpolated with
    /// premultiplied alpha, and the first and last stops' colors extend
    /// past the ends of the line.
    LinearGradient {
        /// Rectangle to fill.
        rect: Rect,
        /// Corner radii in CSS pixels, already fit to `rect`; all zero for
        /// square corners.
        radii: CornerRadii,
        /// The first tile. Nothing paints where no tile reaches.
        tile: Rect,
        /// Whether tiles repeat horizontally to cover `rect`.
        repeat_x: bool,
        /// Whether tiles repeat vertically to cover `rect`.
        repeat_y: bool,
        /// For [`GradientShape::Linear`], the gradient line's start
        /// `(x, y)`, relative to the tile's top-left corner; ignored for
        /// other shapes.
        start: (f32, f32),
        /// For [`GradientShape::Linear`], the gradient line's end, relative
        /// to the tile's top-left corner; ignored for other shapes.
        end: (f32, f32),
        /// At least two stops whose offsets never decrease.
        stops: Vec<GradientStop>,
        /// The gradient's geometry.
        shape: GradientShape,
    },
    /// Fills a rectangle, optionally rounded, with tiles of a picture.
    ///
    /// Painted for each `url()` background layer whose image loaded. Each
    /// tile is the picture stretched to the tile's size. The renderer looks
    /// `image` up in its image store and draws nothing when it has no
    /// picture for it.
    BackgroundImage {
        /// Rectangle to fill: the layer's `background-clip` box.
        rect: Rect,
        /// Corner radii in CSS pixels, already fit to `rect`; all zero for
        /// square corners.
        radii: CornerRadii,
        /// The first tile, placed by `background-position` and sized by
        /// `background-size`. Nothing paints where no tile reaches.
        tile: Rect,
        /// Whether tiles repeat horizontally to cover `rect`.
        repeat_x: bool,
        /// Whether tiles repeat vertically to cover `rect`.
        repeat_y: bool,
        /// Which picture to draw.
        image: ImageKey,
    },
    /// Fills a blurred, optionally rounded rectangle: one outer `box-shadow`.
    ///
    /// Painted below the box's background. `rect` and `radii` are the shadow
    /// shape before blurring (the border box offset and grown by the
    /// spread). The renderer fades the edges with a Gaussian of standard
    /// deviation `blur / 2`, so paint reaches about `blur` pixels past
    /// `rect`. A `blur` of 0 is a sharp-edged fill.
    BoxShadow {
        /// The shadow shape before blurring.
        rect: Rect,
        /// Corner radii in CSS pixels, already fit to `rect`; all zero for
        /// a square shadow.
        radii: CornerRadii,
        /// The CSS blur radius in CSS pixels, never negative.
        blur: f32,
        /// Shadow color.
        color: Color,
    },
    /// Draws a run of text.
    Text {
        /// Snap each glyph origin to device pixels for the optimizeSpeed rendering hint.
        /// Other hints retain fractional glyph positions; shaping is not implemented.
        snap_glyphs: bool,
        /// Left edge of the first glyph's advance.
        x: f32,
        /// The alphabetic baseline the glyphs sit on.
        baseline: f32,
        /// Font size; the renderer scales its glyphs to it.
        font_size: f32,
        /// Extra advance after each character, in CSS pixels.
        letter_spacing: f32,
        /// The face layout measured the run with
        /// ([`layout::TextFragment::font`]); [`FontId::DEFAULT`] for the
        /// renderer's default font.
        font: FontId,
        /// Text to draw.
        text: String,
        /// Text color.
        color: Color,
        /// Embolden the glyphs: the run wants a bold weight (600 or more)
        /// but its face is not bold. Advances are unchanged.
        synthetic_bold: bool,
        /// Slant the glyphs: the run wants italic or oblique but its face
        /// is upright.
        synthetic_italic: bool,
        /// A rectangle the glyphs must not paint outside; `None` means
        /// unclipped. Set for text inside form controls
        /// ([`layout::TextFragment::clip`]).
        clip: Option<Rect>,
    },
    /// Strokes a straight line segment with round caps.
    ///
    /// Painted for the check mark of checked checkboxes.
    StrokeLine {
        /// Start point `(x, y)`.
        from: (f32, f32),
        /// End point `(x, y)`.
        to: (f32, f32),
        /// Stroke width; the line covers points within `width / 2` of the
        /// segment.
        width: f32,
        /// Stroke color.
        color: Color,
    },
    /// Draws a picture (a decoded bitmap or an SVG document) stretched to
    /// fill `rect`.
    ///
    /// Painted for replaced elements such as `<img>`, a `<video>` poster, and
    /// inline `<svg>`. The
    /// renderer looks `image` up in its image store and draws nothing when
    /// it has no picture for it.
    Image {
        /// The replaced box's content box.
        rect: Rect,
        /// Which picture to draw.
        image: ImageKey,
        /// How the picture is fitted into `rect` (`object-fit`).
        fit: ObjectFit,
        /// Horizontal and vertical alignment within the remaining free space
        /// (`object-position`); percentages resolve against that free space.
        position: (layout::LengthPercentage, layout::LengthPercentage),
    },
    /// Clips the items that follow, up to the next `Clip` or the end of the
    /// current layer, to `rect`; `None` removes the clip.
    ///
    /// Painted for `overflow` other than `visible`. The rectangle is in the
    /// current layer's coordinates. A layer starts unclipped; the clip in
    /// effect before [`DisplayItem::BeginLayer`] returns after the matching
    /// [`DisplayItem::EndLayer`] and clips the finished layer as it is drawn.
    Clip {
        /// The clip rectangle, or `None` for no clip.
        rect: Option<Rect>,
    },
    /// Starts a group: the items up to the matching [`DisplayItem::EndLayer`]
    /// are drawn onto a transparent surface, which is then mapped through
    /// `transform` and blended over what is below at `opacity`.
    ///
    /// Painted for boxes with an `opacity` below 1, a `transform` or a `filter`. Groups
    /// nest.
    BeginLayer {
        /// Group opacity, from 0 to 1.
        opacity: f32,
        /// Filter functions applied to the group's pixels, in order, before
        /// `opacity` and `transform`; empty for none.
        filter: std::sync::Arc<[layout::FilterFunction]>,
        /// Maps the group's content (CSS pixels) to where it is drawn;
        /// `None` draws it in place.
        transform: Option<Affine>,
    },
    /// Ends the group the matching [`DisplayItem::BeginLayer`] started.
    EndLayer,
    /// Cuts away part of the group the enclosing [`DisplayItem::BeginLayer`]
    /// started, once the group is finished. Appears directly after the
    /// `BeginLayer`; several apply together, multiplying their coverage.
    /// Ignored outside a layer.
    LayerEffect(LayerEffect),
}

/// How a group is cut: a clip shape (`clip`, `clip-path`) or an alpha mask
/// (`mask-image`). Coordinates are in the group's own space (before its
/// transform), in CSS pixels.
#[derive(Debug, Clone, PartialEq)]
pub enum LayerEffect {
    /// Keeps only what is inside the shape. Edges are antialiased.
    Shape(ClipShape),
    /// Multiplies the group's alpha by the coverage of the mask layers.
    Mask(Vec<MaskLayerItems>),
}

/// A region a group is clipped to, in CSS pixels.
#[derive(Debug, Clone, PartialEq)]
pub enum ClipShape {
    /// A rectangle. A zero width or height clips everything.
    Rect(Rect),
    /// A rectangle with elliptical corners.
    RoundedRect {
        /// The rectangle.
        rect: Rect,
        /// Corner radii, already fit to `rect`.
        radii: CornerRadii,
    },
    /// The ellipse inscribed in a bounding rectangle.
    Ellipse(Rect),
    /// A closed polygon through `points`.
    Polygon {
        /// The vertices `(x, y)` in order; fewer than three clip everything.
        points: Vec<(f32, f32)>,
        /// Whether the even-odd fill rule applies instead of non-zero.
        even_odd: bool,
    },
}

/// One layer of a mask: ordinary paint items whose alpha (not color) is the
/// layer's coverage.
#[derive(Debug, Clone, PartialEq)]
pub struct MaskLayerItems {
    /// Items drawn, in order, onto a transparent surface the size of the
    /// group. Empty means the layer covers nothing.
    pub items: Vec<DisplayItem>,
    /// How this layer combines with the layers after it in the list, which
    /// are below it. The last layer's value has no effect.
    pub composite: MaskComposite,
}

/// An ordered list of paint commands, drawn back to front.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct DisplayList {
    /// Commands in draw order.
    pub items: Vec<DisplayItem>,
}

/// Converts standalone boxes into a display list, in the order given.
///
/// Each box with a background produces one [`DisplayItem::FillRect`]; boxes
/// without one produce nothing. For documents, use [`crate::paint_document`],
/// which also orders painting per CSS.
pub fn build_display_list(boxes: &[PaintBox]) -> DisplayList {
    let list = DisplayList {
        items: boxes
            .iter()
            .filter_map(|paint_box| {
                paint_box.background.map(|color| DisplayItem::FillRect {
                    rect: paint_box.rect,
                    color,
                })
            })
            .collect(),
    };
    log::debug!(
        "display list built from {} paint boxes: {} items",
        boxes.len(),
        list.items.len()
    );
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_boxes_yields_empty_display_list() {
        assert!(build_display_list(&[]).items.is_empty());
    }
}
