//! Resolution of `clip`, `clip-path`, and `mask-*` into display items.

use layout::{
    BackgroundBox, BasicShape, ClipPath, ClipRect, LayoutBox, MaskLayer, ReferenceBox, ShapeRadius,
};

use crate::{ClipShape, CornerRadii, DisplayItem, LayerEffect, MaskLayerItems, Rect};

/// The effect items to place right after the [`DisplayItem::BeginLayer`] of
/// `layout_box`, drawn `scroll_y` pixels scrolled. Empty when the box has no
/// effects.
///
/// A mask whose layers all paint nothing (every image missing or empty) is
/// skipped instead of hiding the box, since an image that has not loaded
/// should not erase content.
pub(crate) fn layer_effects(layout_box: &LayoutBox, scroll_y: f32) -> Vec<DisplayItem> {
    let Some(effects) = &layout_box.style.effects else {
        return Vec::new();
    };
    let border_box = layout_box.rect.translate(0.0, -scroll_y);
    let border = layout_box.style.border_width;
    let padding = layout_box.padding;
    let reference = |which: ReferenceBox| {
        let which = match which {
            ReferenceBox::BorderBox => BackgroundBox::BorderBox,
            ReferenceBox::PaddingBox => BackgroundBox::PaddingBox,
            ReferenceBox::ContentBox => BackgroundBox::ContentBox,
        };
        which.of(border_box, border, padding)
    };
    let mut items = Vec::new();
    if let Some(clip) = &effects.clip {
        items.push(effect(ClipShape::Rect(clip_rect(clip, border_box))));
    }
    if let Some(path) = &effects.clip_path {
        let radii = layout_box.style.border_radius.resolve(border_box);
        items.push(effect(clip_path_shape(
            path,
            reference(path.reference),
            radii,
        )));
    }
    if !effects.mask.is_empty() {
        let layers: Vec<MaskLayerItems> = effects
            .mask
            .iter()
            .map(|mask| {
                mask_layer(mask, border_box, &|which| {
                    which.of(border_box, border, padding)
                })
            })
            .collect();
        if layers.iter().any(|layer| !layer.items.is_empty()) {
            items.push(DisplayItem::LayerEffect(LayerEffect::Mask(layers)));
        }
    }
    items
}

fn effect(shape: ClipShape) -> DisplayItem {
    DisplayItem::LayerEffect(LayerEffect::Shape(shape))
}

fn mask_layer(
    mask: &MaskLayer,
    border_box: Rect,
    boxes: &dyn Fn(BackgroundBox) -> Rect,
) -> MaskLayerItems {
    MaskLayerItems {
        items: crate::background::layers(
            std::slice::from_ref(&mask.layer),
            border_box,
            CornerRadii::default(),
            boxes,
            false,
        ),
        composite: mask.composite,
    }
}

/// The region `clip: rect()` leaves visible, from the border box.
fn clip_rect(clip: &ClipRect, border_box: Rect) -> Rect {
    let top = border_box.y + clip.top.unwrap_or(0.0);
    let bottom = border_box.y + clip.bottom.unwrap_or(border_box.height);
    let left = border_box.x + clip.left.unwrap_or(0.0);
    let right = border_box.x + clip.right.unwrap_or(border_box.width);
    Rect {
        x: left,
        y: top,
        width: (right - left).max(0.0),
        height: (bottom - top).max(0.0),
    }
}

/// The shape of `path` in `area`, the resolved reference box. `radii` are
/// the border box's resolved corner radii, used by a bare border-box.
fn clip_path_shape(path: &ClipPath, area: Rect, radii: CornerRadii) -> ClipShape {
    match &path.shape {
        BasicShape::Box => {
            if path.reference == ReferenceBox::BorderBox && !radii.is_zero() {
                ClipShape::RoundedRect { rect: area, radii }
            } else {
                ClipShape::Rect(area)
            }
        }
        BasicShape::Inset { insets, radii } => {
            let [top, right, bottom, left] = [
                insets[0].resolve(area.height),
                insets[1].resolve(area.width),
                insets[2].resolve(area.height),
                insets[3].resolve(area.width),
            ];
            let rect = Rect {
                x: area.x + left,
                y: area.y + top,
                width: (area.width - left - right).max(0.0),
                height: (area.height - top - bottom).max(0.0),
            };
            let radii = radii.resolve(rect);
            if radii.is_zero() {
                ClipShape::Rect(rect)
            } else {
                ClipShape::RoundedRect { rect, radii }
            }
        }
        BasicShape::Circle { radius, center } => {
            let (cx, cy) = (
                area.x + center.0.resolve(area.width),
                area.y + center.1.resolve(area.height),
            );
            let reference = ((area.width.powi(2) + area.height.powi(2)) / 2.0).sqrt();
            let sides = edge_distances((cx, cy), area);
            let r = shape_radius(*radius, reference, &sides).max(0.0);
            ClipShape::Ellipse(Rect {
                x: cx - r,
                y: cy - r,
                width: 2.0 * r,
                height: 2.0 * r,
            })
        }
        BasicShape::Ellipse { radii, center } => {
            let (cx, cy) = (
                area.x + center.0.resolve(area.width),
                area.y + center.1.resolve(area.height),
            );
            let sides = edge_distances((cx, cy), area);
            let rx = shape_radius(radii.0, area.width, &sides[..2]).max(0.0);
            let ry = shape_radius(radii.1, area.height, &sides[2..]).max(0.0);
            ClipShape::Ellipse(Rect {
                x: cx - rx,
                y: cy - ry,
                width: 2.0 * rx,
                height: 2.0 * ry,
            })
        }
        BasicShape::Polygon { even_odd, points } => ClipShape::Polygon {
            points: points
                .iter()
                .map(|(x, y)| {
                    (
                        area.x + x.resolve(area.width),
                        area.y + y.resolve(area.height),
                    )
                })
                .collect(),
            even_odd: *even_odd,
        },
    }
}

/// A `circle()` or `ellipse()` radius in CSS pixels. `basis` is what
/// percentages resolve against and `sides` the distances from the center
/// to the reference box's edges that the side keywords choose among.
fn shape_radius(radius: ShapeRadius, basis: f32, sides: &[f32]) -> f32 {
    match radius {
        ShapeRadius::Length(length) => length.resolve(basis),
        ShapeRadius::ClosestSide => sides.iter().copied().fold(f32::INFINITY, f32::min),
        ShapeRadius::FarthestSide => sides.iter().copied().fold(0.0, f32::max),
    }
}

/// The distances from `(cx, cy)` to the left, right, top, and bottom edges
/// of `area`.
fn edge_distances((cx, cy): (f32, f32), area: Rect) -> [f32; 4] {
    [
        cx - area.x,
        area.right() - cx,
        cy - area.y,
        area.bottom() - cy,
    ]
    .map(f32::abs)
}
