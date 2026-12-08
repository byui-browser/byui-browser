//! Painting of background image layers.

use layout::{BackgroundBox, BackgroundImage, BackgroundLayer};

use crate::{CornerRadii, DisplayItem, GradientStop, Rect};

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
            let gradient = match &layer.image {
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
                BackgroundImage::LinearGradient(gradient) => gradient,
            };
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
        let opaque = match &layer.image {
            BackgroundImage::LinearGradient(gradient) => {
                gradient.is_opaque()
                    && tile.width > 0.0
                    && tile.height > 0.0
                    && covers_x
                    && covers_y
            }
            BackgroundImage::None | BackgroundImage::Url(_) => false,
        };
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
