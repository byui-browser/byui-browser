//! Box tree construction and layout.
//!
//! This crate turns an HTML document and its computed CSS styles into a
//! fragment tree in CSS pixels: block boxes, line boxes, and text runs with
//! absolute positions. It sits between `css` and `paint`; it does not
//! rasterize pixels or talk to a GPU. Text is measured through the
//! [`FontMetrics`] trait so that layout and the renderer agree on glyph sizes.
//!
//! Start with [`layout_document`]; see its documentation for what is and is
//! not implemented.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod background;
mod block;
mod box_tree;
mod container;
mod control;
mod effects;
mod filter;
mod fonts;
mod geometry;
mod grid;
mod inline;
mod layout;
mod positioned;
mod radius;
mod rectangle;
mod replaced;
mod shadow;
mod style;
mod table;
mod transform;
mod tree;

pub use background::{
    BackgroundBox, BackgroundImage, BackgroundLayer, BackgroundLength, BackgroundPosition,
    BackgroundRepeat, BackgroundSize, ColorStop, ConicGradient, GradientDirection, LinearGradient,
    RadialExtent, RadialGradient, RadialShape, RadialSize, UrlImage,
};
pub use container::container_sizes;
pub use control::{CHECKBOX_RADIO_SIZE, ControlKind, ToggleControl};
pub use effects::{
    BasicShape, ClipPath, ClipRect, LayerEffects, MaskComposite, MaskLayer, ReferenceBox,
    ShapeRadius,
};
pub use filter::FilterFunction;
pub use fonts::{FontId, FontMetrics, VerticalMetrics};
pub use geometry::{Edges, Rect, Sides, Size};
pub use layout::{layout_document, layout_document_with_images};
pub use radius::{BorderRadius, CornerRadii, CornerRadius, Corners, LengthPercentage};
pub use rectangle::create_rectangle;
pub use replaced::{Embed, ImageKey, ImageMetrics, NoImages};
pub use shadow::BoxShadow;
pub use style::ObjectFit;
pub use transform::{Affine, Transform, TransformFunction};
pub use tree::{
    BoxKind, BoxStyle, InlineBoxFragment, LayoutBox, LayoutTree, LineBox, LineFragment, PaintItem,
    Placement, TextFragment,
};

#[cfg(test)]
mod tests;
