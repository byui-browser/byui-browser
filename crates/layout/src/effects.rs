//! Layer effects that cut away parts of a box and its descendants: the
//! `clip` property, `clip-path`, and CSS masking (`mask-image` and friends).
//!
//! A box with any of these paints as a group (see [`crate::LayoutBox::is_layer`])
//! so the painter can apply the cut to the finished group.

use std::sync::Arc;

use css::values::LengthContext;

use crate::background::{build_layers, function, parse_background_image, parse_length, split};
use crate::{
    BackgroundBox, BackgroundImage, BackgroundLayer, BackgroundLength, BorderRadius, CornerRadius,
    Corners, LengthPercentage,
};

/// The parsed `clip`, `clip-path`, and `mask-*` properties of one box.
///
/// Limitations: `clip-path: url(#id)` (SVG clip paths) and `mask-image:
/// url(#id)` (SVG masks) are not supported and leave the box unaffected;
/// `mask-mode` (luminance masks), `mask-clip`, `mask-type`, and
/// `clip-path: path()` are not supported either. Only the alpha channel of a
/// mask layer is used.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LayerEffects {
    /// `clip: rect(...)`, which only applies to absolutely and fixed
    /// positioned boxes.
    pub clip: Option<ClipRect>,
    /// The `clip-path` basic shape or box.
    pub clip_path: Option<ClipPath>,
    /// The `mask-image` layers, first (topmost) layer first.
    pub mask: Vec<MaskLayer>,
}

impl LayerEffects {
    /// Whether no property cuts the box, so it needs no group.
    pub fn is_empty(&self) -> bool {
        self.clip.is_none() && self.clip_path.is_none() && self.mask.is_empty()
    }
}

/// A `clip: rect(top, right, bottom, left)` value. Offsets are CSS pixels
/// from the border box's top-left corner; `None` is `auto`, which is the
/// border box's own edge.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClipRect {
    /// The top edge's offset from the top of the border box.
    pub top: Option<f32>,
    /// The right edge's offset from the left of the border box.
    pub right: Option<f32>,
    /// The bottom edge's offset from the top of the border box.
    pub bottom: Option<f32>,
    /// The left edge's offset from the left of the border box.
    pub left: Option<f32>,
}

/// The reference box a `clip-path` shape is resolved against.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ReferenceBox {
    /// The border box (the default). `margin-box`, `fill-box`, `stroke-box`,
    /// and `view-box` also use it.
    #[default]
    BorderBox,
    /// The padding box.
    PaddingBox,
    /// The content box.
    ContentBox,
}

/// A computed `clip-path`.
#[derive(Debug, Clone, PartialEq)]
pub struct ClipPath {
    /// The clipping region within the reference box.
    pub shape: BasicShape,
    /// The box the shape's percentages and offsets are relative to.
    pub reference: ReferenceBox,
}

/// A `<basic-shape>` radius for `circle()` and `ellipse()`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ShapeRadius {
    /// An explicit length or percentage of the reference box.
    Length(BackgroundLength),
    /// The distance to the nearest side of the reference box.
    ClosestSide,
    /// The distance to the farthest side of the reference box.
    FarthestSide,
}

/// A `clip-path` shape. Positions are relative to the reference box's
/// top-left corner.
#[derive(Debug, Clone, PartialEq)]
pub enum BasicShape {
    /// Only a reference box was given: clip to it, with the box's rounded
    /// corners (`border-radius`) when it is the border box.
    Box,
    /// `inset()`.
    Inset {
        /// The top, right, bottom, and left insets from the box's edges.
        insets: [BackgroundLength; 4],
        /// The `round` corner radii.
        radii: BorderRadius,
    },
    /// `circle()`.
    Circle {
        /// The circle's radius; percentages resolve against
        /// `sqrt((width² + height²) / 2)`.
        radius: ShapeRadius,
        /// The center `(x, y)`.
        center: (BackgroundLength, BackgroundLength),
    },
    /// `ellipse()`.
    Ellipse {
        /// The horizontal and vertical radii.
        radii: (ShapeRadius, ShapeRadius),
        /// The center `(x, y)`.
        center: (BackgroundLength, BackgroundLength),
    },
    /// `polygon()`.
    Polygon {
        /// Whether the `evenodd` fill rule applies instead of `nonzero`.
        even_odd: bool,
        /// The vertices.
        points: Vec<(BackgroundLength, BackgroundLength)>,
    },
}

/// How a mask layer combines with the layers below it (`mask-composite`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MaskComposite {
    /// The layers' coverages add up (source-over).
    #[default]
    Add,
    /// This layer's coverage minus what the layers below cover.
    Subtract,
    /// Only where both this layer and the layers below cover.
    Intersect,
    /// Where exactly one of this layer and the layers below covers.
    Exclude,
}

/// One `mask-image` layer.
#[derive(Debug, Clone, PartialEq)]
pub struct MaskLayer {
    /// The image, its position, size, repeat, and origin. The clip is
    /// ignored: masks always cover the border box.
    pub layer: BackgroundLayer,
    /// How this layer combines with the layers below it.
    pub composite: MaskComposite,
}

/// Parses the effect properties from `get`, which reads the box's computed
/// declarations. `absolute` is whether `position` is `absolute` or `fixed`,
/// the only case where `clip` applies. Returns `None` when nothing applies.
pub(crate) fn parse<'a>(
    get: &impl Fn(&str) -> Option<&'a str>,
    absolute: bool,
    context: &LengthContext,
    current_color: css::CssColor,
) -> Option<Arc<LayerEffects>> {
    let mut effects = LayerEffects::default();
    if absolute && let Some(value) = get("clip") {
        effects.clip = parse_clip(value, context);
    }
    if let Some(value) = get("clip-path") {
        effects.clip_path = parse_clip_path(value, context);
    }
    if let Some(value) = get("mask-image") {
        effects.mask = parse_mask(value, get, context, current_color);
    }
    (!effects.is_empty()).then(|| Arc::new(effects))
}

/// Parses `rect(top, right, bottom, left)`; `auto` and invalid values are
/// `None`.
fn parse_clip(value: &str, context: &LengthContext) -> Option<ClipRect> {
    let lower = value.trim().to_ascii_lowercase();
    let arguments = function(&lower, "rect")?.replace(',', " ");
    let edges: Vec<Option<f32>> = split(&arguments, ' ')
        .into_iter()
        .map(|token| {
            if token == "auto" {
                Some(None)
            } else {
                css::values::parse_length(token).map(|length| Some(length.to_px(context)))
            }
        })
        .collect::<Option<_>>()?;
    let [top, right, bottom, left] = edges[..] else {
        return None;
    };
    Some(ClipRect {
        top,
        right,
        bottom,
        left,
    })
}

fn reference_box(token: &str) -> Option<ReferenceBox> {
    match token {
        "border-box" | "margin-box" | "fill-box" | "stroke-box" | "view-box" => {
            Some(ReferenceBox::BorderBox)
        }
        "padding-box" => Some(ReferenceBox::PaddingBox),
        "content-box" => Some(ReferenceBox::ContentBox),
        _ => None,
    }
}

/// Parses a `clip-path` value: `none`, a basic shape, a reference box, or a
/// shape followed by a box. `url()` and `path()` are unsupported.
fn parse_clip_path(value: &str, context: &LengthContext) -> Option<ClipPath> {
    let lower = value.trim().to_ascii_lowercase();
    let mut shape = None;
    let mut reference = None;
    for token in split(&lower, ' ') {
        if let Some(parsed) = reference_box(token) {
            reference = Some(parsed);
        } else if shape.is_none() {
            shape = Some(parse_shape(token, context)?);
        } else {
            return None;
        }
    }
    if shape.is_none() && reference.is_none() {
        return None;
    }
    Some(ClipPath {
        shape: shape.unwrap_or(BasicShape::Box),
        reference: reference.unwrap_or_default(),
    })
}

fn parse_shape(token: &str, context: &LengthContext) -> Option<BasicShape> {
    if let Some(arguments) = function(token, "inset") {
        return parse_inset(arguments, context);
    }
    if let Some(arguments) = function(token, "circle") {
        let (radii, center) = parse_round_shape(arguments, context, 1)?;
        return Some(BasicShape::Circle {
            radius: radii[0],
            center,
        });
    }
    if let Some(arguments) = function(token, "ellipse") {
        let (radii, center) = parse_round_shape(arguments, context, 2)?;
        return Some(BasicShape::Ellipse {
            radii: (radii[0], radii[1]),
            center,
        });
    }
    if let Some(arguments) = function(token, "polygon") {
        return parse_polygon(arguments, context);
    }
    None
}

/// The four values of a one-to-four value list in top, right, bottom, left
/// (or top-left, top-right, bottom-right, bottom-left) order.
fn expand_four<T: Copy>(values: &[T]) -> Option<[T; 4]> {
    Some(match *values {
        [a] => [a, a, a, a],
        [a, b] => [a, b, a, b],
        [a, b, c] => [a, b, c, b],
        [a, b, c, d] => [a, b, c, d],
        _ => return None,
    })
}

fn parse_lp(token: &str, context: &LengthContext) -> Option<LengthPercentage> {
    let length = parse_length(token, context)?;
    if length.px == 0.0 {
        Some(if length.percent == 0.0 {
            LengthPercentage::Px(0.0)
        } else {
            LengthPercentage::Percent(length.percent)
        })
    } else if length.percent == 0.0 {
        Some(LengthPercentage::Px(length.px))
    } else {
        None
    }
}

fn parse_inset(arguments: &str, context: &LengthContext) -> Option<BasicShape> {
    let tokens = split(arguments, ' ');
    let round = tokens.iter().position(|token| *token == "round");
    let (edges, rounding) = match round {
        Some(index) => (&tokens[..index], &tokens[index + 1..]),
        None => (&tokens[..], &[][..]),
    };
    let insets: Vec<BackgroundLength> = edges
        .iter()
        .map(|token| parse_length(token, context))
        .collect::<Option<_>>()?;
    let insets = expand_four(&insets)?;
    let mut radii = BorderRadius::default();
    if round.is_some() {
        let slash = rounding.iter().position(|token| *token == "/");
        let (horizontal, vertical) = match slash {
            Some(index) => (&rounding[..index], &rounding[index + 1..]),
            None => (rounding, rounding),
        };
        let lengths = |tokens: &[&str]| -> Option<[LengthPercentage; 4]> {
            let parsed: Vec<LengthPercentage> = tokens
                .iter()
                .map(|token| parse_lp(token, context))
                .collect::<Option<_>>()?;
            expand_four(&parsed)
        };
        let (horizontal, vertical) = (lengths(horizontal)?, lengths(vertical)?);
        radii = Corners::from_array(std::array::from_fn(|corner| CornerRadius {
            horizontal: horizontal[corner],
            vertical: vertical[corner],
        }));
    }
    Some(BasicShape::Inset { insets, radii })
}

/// The radii and center of a `circle()` (`count` 1) or `ellipse()`
/// (`count` 2): `[<radius>{count}] [at <position>]`.
type RoundShape = (Vec<ShapeRadius>, (BackgroundLength, BackgroundLength));

fn parse_round_shape(arguments: &str, context: &LengthContext, count: usize) -> Option<RoundShape> {
    let tokens = split(arguments, ' ');
    let at = tokens.iter().position(|token| *token == "at");
    let (radii, position) = match at {
        Some(index) => (&tokens[..index], &tokens[index + 1..]),
        None => (&tokens[..], &[][..]),
    };
    let mut parsed: Vec<ShapeRadius> = radii
        .iter()
        .map(|token| match *token {
            "closest-side" => Some(ShapeRadius::ClosestSide),
            "farthest-side" => Some(ShapeRadius::FarthestSide),
            other => {
                let length = parse_length(other, context)?;
                (length.px >= 0.0 && length.percent >= 0.0).then_some(ShapeRadius::Length(length))
            }
        })
        .collect::<Option<_>>()?;
    if parsed.is_empty() {
        parsed = vec![ShapeRadius::ClosestSide; count];
    } else if parsed.len() != count {
        return None;
    }
    let center = if at.is_some() {
        parse_position(position, context)?
    } else {
        (
            BackgroundLength::percent(50.0),
            BackgroundLength::percent(50.0),
        )
    };
    Some((parsed, center))
}

/// Parses a one- or two-component `<position>` made of keywords and
/// lengths (the four-value offset form is not supported).
fn parse_position(
    tokens: &[&str],
    context: &LengthContext,
) -> Option<(BackgroundLength, BackgroundLength)> {
    // The length, and whether the keyword fixes the x axis or the y axis.
    let component = |token: &str| -> Option<(BackgroundLength, bool, bool)> {
        Some(match token {
            "left" => (BackgroundLength::percent(0.0), true, false),
            "right" => (BackgroundLength::percent(100.0), true, false),
            "top" => (BackgroundLength::percent(0.0), false, true),
            "bottom" => (BackgroundLength::percent(100.0), false, true),
            "center" => (BackgroundLength::percent(50.0), false, false),
            other => (parse_length(other, context)?, false, false),
        })
    };
    let center = BackgroundLength::percent(50.0);
    match tokens {
        [one] => {
            let (value, _, is_y) = component(one)?;
            Some(if is_y {
                (center, value)
            } else {
                (value, center)
            })
        }
        [first, second] => {
            let (a, a_x, a_y) = component(first)?;
            let (b, b_x, b_y) = component(second)?;
            if a_y || b_x {
                if a_x || b_y {
                    return None;
                }
                Some((b, a))
            } else {
                Some((a, b))
            }
        }
        _ => None,
    }
}

fn parse_polygon(arguments: &str, context: &LengthContext) -> Option<BasicShape> {
    let mut parts = split(arguments, ',');
    let mut even_odd = false;
    if let Some(rule) = parts.first().copied()
        && matches!(rule, "nonzero" | "evenodd")
    {
        even_odd = rule == "evenodd";
        parts.remove(0);
    }
    let points: Vec<_> = parts
        .into_iter()
        .map(|point| match split(point, ' ')[..] {
            [x, y] => Some((parse_length(x, context)?, parse_length(y, context)?)),
            _ => None,
        })
        .collect::<Option<_>>()?;
    (!points.is_empty()).then_some(BasicShape::Polygon { even_odd, points })
}

/// Builds the mask layers from `mask-image` and its sibling longhands.
/// Layers whose image is `none` or unsupported are dropped.
fn parse_mask<'a>(
    value: &str,
    get: &impl Fn(&str) -> Option<&'a str>,
    context: &LengthContext,
    current_color: css::CssColor,
) -> Vec<MaskLayer> {
    let Some(images) = parse_background_image(value, context, current_color) else {
        return Vec::new();
    };
    // Mask layers reuse the background machinery: the same longhands under
    // `mask-` names, with a border-box origin by default.
    let lookup = |property: &str| match property.strip_prefix("background-") {
        Some("origin") => Some(get("mask-origin").unwrap_or("border-box").to_owned()),
        Some(name) => get(&format!("mask-{name}")).map(str::to_owned),
        None => None,
    };
    let composites: Vec<MaskComposite> = get("mask-composite")
        .map(|value| {
            split(&value.to_ascii_lowercase(), ',')
                .into_iter()
                .map(|keyword| match keyword {
                    "subtract" => MaskComposite::Subtract,
                    "intersect" => MaskComposite::Intersect,
                    "exclude" => MaskComposite::Exclude,
                    _ => MaskComposite::Add,
                })
                .collect()
        })
        .filter(|list: &Vec<MaskComposite>| !list.is_empty())
        .unwrap_or_else(|| vec![MaskComposite::Add]);
    build_layers(images, lookup, context)
        .into_iter()
        .enumerate()
        .filter(|(_, layer)| layer.image != BackgroundImage::None)
        .map(|(index, mut layer)| {
            layer.clip = BackgroundBox::BorderBox;
            MaskLayer {
                layer,
                composite: composites[index % composites.len()],
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> LengthContext {
        LengthContext {
            font_size: 16.0,
            root_font_size: 16.0,
            viewport_width: 800.0,
            viewport_height: 600.0,
        }
    }

    fn effects(absolute: bool, declarations: &[(&str, &str)]) -> Option<Arc<LayerEffects>> {
        let get = |property: &str| {
            declarations
                .iter()
                .find(|(name, _)| *name == property)
                .map(|(_, value)| *value)
        };
        parse(
            &get,
            absolute,
            &context(),
            css::parse_color("black").unwrap(),
        )
    }

    #[test]
    fn clip_rect_applies_to_positioned_boxes_only() {
        let clip = &[("clip", "rect(1px, 2px, 3px, auto)")];
        assert!(effects(false, clip).is_none());
        let parsed = effects(true, clip).unwrap();
        assert_eq!(
            parsed.clip,
            Some(ClipRect {
                top: Some(1.0),
                right: Some(2.0),
                bottom: Some(3.0),
                left: None
            })
        );
        let spaced = effects(true, &[("clip", "rect(0 0 0 0)")]).unwrap();
        assert_eq!(spaced.clip.unwrap().left, Some(0.0));
        assert!(effects(true, &[("clip", "auto")]).is_none());
    }

    #[test]
    fn clip_path_shapes_parse() {
        let shape = |value: &str| {
            effects(false, &[("clip-path", value)]).map(|e| e.clip_path.clone().unwrap())
        };
        assert!(matches!(
            shape("inset(10px 20px round 5px)").unwrap().shape,
            BasicShape::Inset { .. }
        ));
        assert!(matches!(
            shape("circle(50% at 25% 75%)").unwrap().shape,
            BasicShape::Circle { .. }
        ));
        assert!(matches!(
            shape("ellipse(10px 20px)").unwrap().shape,
            BasicShape::Ellipse { .. }
        ));
        assert!(matches!(
            shape("polygon(evenodd, 0 0, 10px 0, 5px 10px)")
                .unwrap()
                .shape,
            BasicShape::Polygon { even_odd: true, .. }
        ));
        let boxed = shape("padding-box").unwrap();
        assert_eq!(boxed.shape, BasicShape::Box);
        assert_eq!(boxed.reference, ReferenceBox::PaddingBox);
        assert!(shape("none").is_none());
        assert!(shape("url(#clip)").is_none());
        assert!(shape("circle(1px 2px)").is_none());
    }

    #[test]
    fn mask_layers_keep_their_composite_and_drop_none() {
        let parsed = effects(
            false,
            &[
                (
                    "mask-image",
                    "linear-gradient(black, transparent), none, url(a.png)",
                ),
                ("mask-composite", "subtract, add, exclude"),
                ("mask-repeat", "no-repeat"),
            ],
        )
        .unwrap();
        assert_eq!(parsed.mask.len(), 2);
        assert_eq!(parsed.mask[0].composite, MaskComposite::Subtract);
        assert_eq!(parsed.mask[1].composite, MaskComposite::Exclude);
        assert!(!parsed.mask[0].layer.repeat.x);
        assert_eq!(parsed.mask[0].layer.origin, BackgroundBox::BorderBox);
        assert!(effects(false, &[("mask-image", "none")]).is_none());
    }
}
