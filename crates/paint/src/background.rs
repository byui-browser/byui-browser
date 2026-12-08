//! Painting of background image layers.

use layout::{BackgroundImage, BackgroundLayer};

use crate::{CornerRadii, DisplayItem, GradientStop, Rect};

/// The display items for `layers`, bottom layer first.
///
/// Each layer paints in `rect` rounded by `radii`, with tiles placed in the
/// positioning area `area`. Only gradients paint; see
/// [`BackgroundLayer`] for the limitations.
pub(crate) fn layers(
    layers: &[BackgroundLayer],
    rect: Rect,
    radii: CornerRadii,
    area: Rect,
) -> Vec<DisplayItem> {
    layers
        .iter()
        .rev()
        .filter_map(|layer| {
            let BackgroundImage::LinearGradient(gradient) = &layer.image else {
                return None;
            };
            let tile = layer.tile(area);
            if !(tile.width > 0.0 && tile.height > 0.0) {
                return None;
            }
            let (start, end) = gradient.line(tile.width, tile.height);
            let length = (end.0 - start.0).hypot(end.1 - start.1);
            let stops = gradient
                .stops
                .iter()
                .zip(gradient.offsets(length))
                .map(|(stop, offset)| GradientStop {
                    offset,
                    color: stop.color.into(),
                })
                .collect();
            Some(DisplayItem::LinearGradient {
                rect,
                radii,
                tile,
                repeat_x: layer.repeat.x,
                repeat_y: layer.repeat.y,
                start,
                end,
                stops,
            })
        })
        .collect()
}

/// Whether some layer's tiles are opaque and cover its positioning area
/// `area`, hiding everything below them there.
pub(crate) fn is_opaque(layers: &[BackgroundLayer], area: Rect) -> bool {
    layers.iter().any(|layer| {
        let tile = layer.tile(area);
        let covers_x = layer.repeat.x || (tile.x <= area.x && tile.right() >= area.right());
        let covers_y = layer.repeat.y || (tile.y <= area.y && tile.bottom() >= area.bottom());
        match &layer.image {
            BackgroundImage::LinearGradient(gradient) => {
                gradient.is_opaque()
                    && tile.width > 0.0
                    && tile.height > 0.0
                    && covers_x
                    && covers_y
            }
            BackgroundImage::None | BackgroundImage::Url => false,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use layout::BackgroundLength;
    use layout::{BackgroundRepeat, BackgroundSize, ColorStop, GradientDirection, LinearGradient};

    fn url() -> BackgroundLayer {
        BackgroundLayer {
            image: BackgroundImage::Url,
            position: Default::default(),
            size: Default::default(),
            repeat: Default::default(),
        }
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
        let first_colors: Vec<_> = layers(&list, AREA, CornerRadii::default(), AREA)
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

    #[test]
    fn empty_positioning_areas_paint_nothing() {
        let empty = Rect { width: 0.0, ..AREA };
        let list = [layer(["red", "blue"])];
        assert!(layers(&list, AREA, CornerRadii::default(), empty).is_empty());
    }

    #[test]
    fn only_a_gradient_with_opaque_stops_is_opaque() {
        assert!(is_opaque(&[layer(["red", "blue"])], AREA));
        assert!(!is_opaque(&[layer(["red", "rgba(0, 0, 0, 0.5)"])], AREA));
        assert!(!is_opaque(&[], AREA));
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
        assert!(is_opaque(&[sized(10.0, true, false)], AREA));
        assert!(is_opaque(&[sized(30.0, false, false)], AREA));
        assert!(!is_opaque(&[sized(10.0, false, true)], AREA));
        assert!(!is_opaque(&[sized(0.0, true, true)], AREA));
    }
}
