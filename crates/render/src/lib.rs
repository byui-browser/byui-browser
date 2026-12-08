//! Software rasterization and compositor primitives.
//!
//! This crate consumes paint commands and produces an RGBA8 frame in device
//! pixels. It is the final stage of this slice; it does not perform layout or
//! HTML parsing. Text is drawn with an [`OutlineFont`] loaded from a font
//! file, or with a small built-in [`BitmapFont`] when no font file is
//! available. Pictures for `<img>` and inline `<svg>` come from an
//! [`ImageStore`]. Rasterizing uses a software buffer rather than a GPU.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod compositor;
mod display_item;
mod fonts;
mod frame;
mod glyph_cache;
mod gradient;
mod images;

pub use compositor::{Compositor, Redraw, RetainedCompositor};
pub use display_item::DisplayItem;
pub use fonts::{BitmapFont, FontCollection, OutlineFont, generic_family_for};
pub use frame::Frame;
pub use images::ImageStore;
