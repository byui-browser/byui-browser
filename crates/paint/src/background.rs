//! Painting of background image layers.

use layout::{BackgroundBox, BackgroundImage, BackgroundLayer, ColorStop};

use crate::{CornerRadii, DisplayItem, GradientShape, GradientStop, Rect};

/// The most stops a repeating gradient is expanded to; a gradient whose
/// period is so short that it would need more is drawn without repeating.
const MAX_REPEATED_STOPS: usize = 4096;

/// The paint stops for `stops` at `offsets`. A `repeating` gradient's stops
/// from the first to the last offset are repeated in both directions to
/// cover offsets 0 to 1 (CSS Images 3 §3.5). Colors are interpolated
/// afterwards like any other gradient, so a repeat with different first and
/// last colors has a hard edge.
fn paint_stops(stops: &[ColorStop], offsets: &[f32], repeating: bool) -> Vec<GradientStop> {
    let base = |shift: f32| {
        stops
            .iter()
            .zip(offsets)
            .map(move |(stop, offset)| GradientStop {
                offset: offset + shift,
                color: stop.color.into(),
            })
    };
    let (Some(&first), Some(&last)) = (offsets.first(), offsets.last()) else {
        return Vec::new();
    };
    let period = last - first;
    if !repeating || period.is_nan() || period <= 0.0 || !period.is_finite() {
        return base(0.0).collect();
    }
    // Repeats `k` place the first stop at `first + k * period`.
    let from = ((0.0 - last) / period).floor() + 1.0;
    let to = ((1.0 - first) / period).ceil() - 1.0;
    if (to - from + 1.0) * stops.len() as f32 > MAX_REPEATED_STOPS as f32 {
        return base(0.0).collect();
    }
    let repeated: Vec<GradientStop> = (from as i32..=to as i32)
        .flat_map(|k| base(k as f32 * period))
        .collect();
    if repeated.is_empty() {
        base(0.0).collect()
    } else {
        repeated
    }
}

/// The display items for `layers`, bottom layer first.
///
/// Each layer's tiles are placed in its `background-origin` box, which
/// `boxes` maps to a rectangle. Each layer paints in `rect` rounded by
/// `radii`; when `clips` is set, a layer whose `background-clip` is not
/// `border-box` paints only in that (square-cornered) box within `rect`.
/// Gradients and loaded `url()` images paint; see [`BackgroundLayer`] for
/// the limitations.
pub(crate) fn layers(
    layers: &[BackgroundLayer],
    rect: Rect,
    radii: CornerRadii,
    boxes: &dyn Fn(BackgroundBox) -> Rect,
    clips: bool,
) -> Vec<DisplayItem> {
    layers
        .iter()
        .rev()
        .filter_map(|layer| {
            let tile = layer.tile(boxes(layer.origin));
            if !(tile.width > 0.0 && tile.height > 0.0) {
                return None;
            }
            let (rect, radii) = if clips && layer.clip != BackgroundBox::BorderBox {
                (intersect(rect, boxes(layer.clip))?, CornerRadii::default())
            } else {
                (rect, radii)
            };
            let (start, end, shape, stops) = match &layer.image {
                BackgroundImage::None => return None,
                BackgroundImage::Url(image) => {
                    return Some(DisplayItem::BackgroundImage {
                        rect,
                        radii,
                        tile,
                        repeat_x: layer.repeat.x,
                        repeat_y: layer.repeat.y,
                        image: image.key.clone(),
                    });
                }
                BackgroundImage::LinearGradient(gradient) => {
                    let (start, end) = gradient.line(tile.width, tile.height);
                    let length = (end.0 - start.0).hypot(end.1 - start.1);
                    let offsets = gradient.offsets(length);
                    let stops = paint_stops(&gradient.stops, &offsets, gradient.repeating);
                    (start, end, GradientShape::Linear, stops)
                }
                BackgroundImage::RadialGradient(gradient) => {
                    let (center, radius) = gradient.geometry(tile.width, tile.height);
                    let offsets = gradient.offsets(radius.0);
                    let stops = paint_stops(&gradient.stops, &offsets, gradient.repeating);
                    let shape = GradientShape::Radial { center, radius };
                    ((0.0, 0.0), (0.0, 0.0), shape, stops)
                }
                BackgroundImage::ConicGradient(gradient) => {
                    let center = gradient.center(tile.width, tile.height);
                    let offsets = gradient.offsets();
                    let stops = paint_stops(&gradient.stops, &offsets, gradient.repeating);
                    let shape = GradientShape::Conic {
                        center,
                        from_degrees: gradient.from_degrees,
                    };
                    ((0.0, 0.0), (0.0, 0.0), shape, stops)
                }
            };
            Some(DisplayItem::LinearGradient {
                rect,
                radii,
                tile,
                repeat_x: layer.repeat.x,
                repeat_y: layer.repeat.y,
                start,
                end,
                stops,
                shape,
            })
        })
        .collect()
}

/// The overlap of `a` and `b`, or `None` when they do not overlap.
fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    let (right, bottom) = (a.right().min(b.right()), a.bottom().min(b.bottom()));
    (right > x && bottom > y).then_some(Rect {
        x,
        y,
        width: right - x,
        height: bottom - y,
    })
}

/// Whether some layer's tiles are opaque and cover the padding box (from
/// `boxes`), hiding everything below them there. Pictures never count,
/// since they may have transparent pixels.
pub(crate) fn is_opaque(layers: &[BackgroundLayer], boxes: &dyn Fn(BackgroundBox) -> Rect) -> bool {
    let area = boxes(BackgroundBox::PaddingBox);
    layers.iter().any(|layer| {
        let tile = layer.tile(boxes(layer.origin));
        let covers_x = layer.repeat.x || (tile.x <= area.x && tile.right() >= area.right());
        let covers_y = layer.repeat.y || (tile.y <= area.y && tile.bottom() >= area.bottom());
        let gradient_opaque = match &layer.image {
            BackgroundImage::LinearGradient(gradient) => Some(gradient.is_opaque()),
            BackgroundImage::RadialGradient(gradient) => Some(gradient.is_opaque()),
            BackgroundImage::ConicGradient(gradient) => Some(gradient.is_opaque()),
            BackgroundImage::None | BackgroundImage::Url(_) => None,
        };
        let opaque = gradient_opaque == Some(true)
            && tile.width > 0.0
            && tile.height > 0.0
            && covers_x
            && covers_y;
        opaque && layer.clip == BackgroundBox::BorderBox
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use layout::{BackgroundLength, BackgroundPosition, ImageKey, Size, UrlImage};
    use layout::{BackgroundRepeat, BackgroundSize, ColorStop, GradientDirection, LinearGradient};

    /// A `url()` layer whose picture is `natural` (`None`: not loaded).
    fn image(natural: Option<Size>) -> BackgroundLayer {
        BackgroundLayer {
            image: BackgroundImage::Url(UrlImage {
                key: ImageKey::Src("sprite.png".into()),
                natural,
                density: 1.0,
            }),
            position: Default::default(),
            size: Default::default(),
            repeat: Default::default(),
            origin: Default::default(),
            clip: BackgroundBox::BorderBox,
        }
    }

    fn url() -> BackgroundLayer {
        image(None)
    }

    fn area(_: BackgroundBox) -> Rect {
        AREA
    }

    fn layer(colors: [&str; 2]) -> BackgroundLayer {
        BackgroundLayer {
            image: BackgroundImage::LinearGradient(LinearGradient {
                direction: GradientDirection::Angle(90.0),
                stops: colors
                    .map(|color| ColorStop {
                        color: css::parse_color(color).unwrap(),
                        position: None,
                    })
                    .to_vec(),
                repeating: false,
            }),
            ..url()
        }
    }

    const AREA: Rect = Rect {
        x: 1.0,
        y: 2.0,
        width: 30.0,
        height: 10.0,
    };

    #[test]
    fn layers_paint_bottom_to_top_and_skip_images_that_do_not_paint() {
        let list = [layer(["red", "blue"]), url(), layer(["lime", "blue"])];
        let first_colors: Vec<_> = layers(&list, AREA, CornerRadii::default(), &area, true)
            .iter()
            .map(|item| match item {
                DisplayItem::LinearGradient { stops, tile, .. } => {
                    assert_eq!(*tile, AREA);
                    (stops[0].color.r, stops[0].color.g)
                }
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(first_colors, [(0, 255), (255, 0)]);
    }

    fn stop(color: &str, percent: f32) -> ColorStop {
        ColorStop {
            color: css::parse_color(color).unwrap(),
            position: Some(BackgroundLength::percent(percent)),
        }
    }

    #[test]
    fn repeating_gradients_expand_their_stops_to_cover_the_range() {
        // Period 0.25 starting at 0: tiles at 0, 0.25, 0.5, 0.75 (and the
        // closing 1.0 stop of the last), plus none below 0.
        let stops = [stop("red", 0.0), stop("blue", 25.0)];
        let offsets = [0.0, 0.25];
        let painted = paint_stops(&stops, &offsets, true);
        let positions: Vec<f32> = painted.iter().map(|stop| stop.offset).collect();
        assert_eq!(positions, [0.0, 0.25, 0.25, 0.5, 0.5, 0.75, 0.75, 1.0]);
        // Not repeating keeps the stops as they are.
        assert_eq!(paint_stops(&stops, &offsets, false).len(), 2);
        // A stop list that starts late repeats backward as well.
        let late = paint_stops(&stops, &[0.5, 0.75], true);
        assert_eq!(late.first().map(|stop| stop.offset), Some(0.0));
        assert!(late.last().is_some_and(|stop| stop.offset >= 1.0));
        // A zero period cannot repeat.
        assert_eq!(paint_stops(&stops, &[0.3, 0.3], true).len(), 2);
    }

    #[test]
    fn radial_and_conic_layers_paint_with_their_shapes() {
        let at_center = layout::BackgroundPosition {
            x: BackgroundLength::percent(50.0),
            y: BackgroundLength::percent(50.0),
        };
        let stops = vec![stop("red", 0.0), stop("blue", 100.0)];
        let radial = BackgroundLayer {
            image: BackgroundImage::RadialGradient(layout::RadialGradient {
                shape: layout::RadialShape::Circle,
                size: layout::RadialSize::Extent(layout::RadialExtent::ClosestSide),
                position: at_center,
                stops: stops.clone(),
                repeating: false,
            }),
            ..url()
        };
        let conic = BackgroundLayer {
            image: BackgroundImage::ConicGradient(layout::ConicGradient {
                from_degrees: 90.0,
                position: at_center,
                stops,
                repeating: false,
            }),
            ..url()
        };
        let items = layers(&[radial, conic], AREA, CornerRadii::default(), &area, true);
        match &items[..] {
            [
                DisplayItem::LinearGradient { shape: conic, .. },
                DisplayItem::LinearGradient { shape: radial, .. },
            ] => {
                assert_eq!(
                    *radial,
                    GradientShape::Radial {
                        center: (15.0, 5.0),
                        radius: (5.0, 5.0),
                    }
                );
                assert_eq!(
                    *conic,
                    GradientShape::Conic {
                        center: (15.0, 5.0),
                        from_degrees: 90.0,
                    }
                );
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn empty_positioning_areas_paint_nothing() {
        let empty = Rect { width: 0.0, ..AREA };
        let list = [layer(["red", "blue"])];
        assert!(layers(&list, AREA, CornerRadii::default(), &|_| empty, true).is_empty());
    }

    #[test]
    fn only_a_gradient_with_opaque_stops_is_opaque() {
        assert!(is_opaque(&[layer(["red", "blue"])], &area));
        assert!(!is_opaque(&[layer(["red", "rgba(0, 0, 0, 0.5)"])], &area));
        assert!(!is_opaque(&[], &area));
        let size = Size {
            width: 4.0,
            height: 4.0,
        };
        assert!(!is_opaque(&[image(Some(size))], &area));
    }

    #[test]
    fn opaque_gradients_must_cover_the_area() {
        let sized = |width: f32, x: bool, y: bool| BackgroundLayer {
            size: BackgroundSize::Explicit {
                width: Some(BackgroundLength::px(width)),
                height: None,
            },
            repeat: BackgroundRepeat { x, y },
            ..layer(["red", "blue"])
        };
        assert!(is_opaque(&[sized(10.0, true, false)], &area));
        assert!(is_opaque(&[sized(30.0, false, false)], &area));
        assert!(!is_opaque(&[sized(10.0, false, true)], &area));
        assert!(!is_opaque(&[sized(0.0, true, true)], &area));
    }

    #[test]
    fn loaded_url_images_paint_sprite_tiles_and_missing_ones_paint_nothing() {
        // `background: url(sprite.png) 0 -261px repeat-x` on a 30x10 box.
        let sprite = BackgroundLayer {
            position: BackgroundPosition {
                x: BackgroundLength::px(0.0),
                y: BackgroundLength::px(-261.0),
            },
            repeat: BackgroundRepeat { x: true, y: false },
            ..image(Some(Size {
                width: 167.0,
                height: 410.0,
            }))
        };
        let items = layers(&[sprite], AREA, CornerRadii::default(), &area, true);
        assert_eq!(
            items,
            [DisplayItem::BackgroundImage {
                rect: AREA,
                radii: CornerRadii::default(),
                tile: Rect {
                    x: 1.0,
                    y: -259.0,
                    width: 167.0,
                    height: 410.0
                },
                repeat_x: true,
                repeat_y: false,
                image: ImageKey::Src("sprite.png".into()),
            }]
        );
        assert!(layers(&[url()], AREA, CornerRadii::default(), &area, true).is_empty());
    }

    #[test]
    fn origin_and_clip_choose_the_boxes() {
        let content = Rect {
            x: 5.0,
            y: 6.0,
            width: 10.0,
            height: 4.0,
        };
        let boxes = |which: BackgroundBox| match which {
            BackgroundBox::ContentBox => content,
            _ => AREA,
        };
        let layer = BackgroundLayer {
            origin: BackgroundBox::ContentBox,
            clip: BackgroundBox::ContentBox,
            ..image(Some(Size {
                width: 2.0,
                height: 2.0,
            }))
        };
        let radii = CornerRadii::from_array(
            [layout::CornerRadius {
                horizontal: 3.0,
                vertical: 3.0,
            }; 4],
        );
        match &layers(std::slice::from_ref(&layer), AREA, radii, &boxes, true)[..] {
            [
                DisplayItem::BackgroundImage {
                    rect, tile, radii, ..
                },
            ] => {
                assert_eq!(*rect, content);
                assert_eq!((tile.x, tile.y), (5.0, 6.0));
                assert_eq!(*radii, CornerRadii::default());
            }
            other => panic!("{other:?}"),
        }
        // Without clipping (the canvas), the layer fills the given rect.
        match &layers(&[layer], AREA, radii, &boxes, false)[..] {
            [DisplayItem::BackgroundImage { rect, .. }] => assert_eq!(*rect, AREA),
            other => panic!("{other:?}"),
        }
    }
}
