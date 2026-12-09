//! Display-list generation from layout output.
//!
//! This crate converts the `layout` fragment tree into ordered paint commands
//! in CSS pixels. It sits between `layout` and `render`; it does not
//! rasterize, allocate a frame buffer, or talk to a GPU.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod background;
mod control;
mod display_list;
mod effects;
mod embed;
mod painter;
mod types;

pub use control::{ACCENT, CONTROL_BORDER, DISABLED};
pub use display_list::{
    ClipShape, DisplayItem, DisplayList, GradientShape, LayerEffect, MaskLayerItems,
    build_display_list,
};
pub use layout::FilterFunction;
pub use painter::{
    CANVAS_COLOR, paint_document, paint_document_band, paint_document_scrolled,
    paint_document_scrolled_with_text_backgrounds,
};
pub use types::{
    Affine, Color, CornerRadii, CornerRadius, FontId, GradientStop, ImageKey, MaskComposite,
    ObjectFit, PaintBox, Rect,
};
