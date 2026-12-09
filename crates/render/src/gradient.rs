//! Linear, radial, and conic gradient sampling.

/// Where a gradient's color offset comes from at a point, in device pixels
/// relative to the tile's top-left corner.
enum Geometry {
    /// Fraction along a line.
    Linear {
        /// The gradient line's start.
        start: (f32, f32),
        /// The gradient line's vector divided by its squared length, so a
        /// dot product with it gives the fraction along the line.
        step: (f32, f32),
    },
    /// Distance from `center` in units of the radii.
    Radial {
        center: (f32, f32),
        radius: (f32, f32),
    },
    /// Clockwise angle from straight up, as a fraction of a turn.
    Conic { center: (f32, f32), from: f32 },
}

/// A gradient tile in device pixels, sampled per pixel.
pub(crate) struct GradientTile {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
    /// Whether the tile repeats horizontally and vertically.
    repeat: [bool; 2],
    geometry: Geometry,
    /// Offsets, never decreasing, with premultiplied colors from 0 to 255.
    stops: Vec<(f32, [f32; 4])>,
}

impl GradientTile {
    /// Converts a [`paint::DisplayItem::LinearGradient`] to device pixels at
    /// `scale`, snapping the tile's edges. A tile is at least one device
    /// pixel wide and tall unless it is empty. Returns `None` when there is
    /// nothing to draw.
    #[cfg(test)]
    pub(crate) fn new(
        tile: &paint::Rect,
        repeat: [bool; 2],
        start: (f32, f32),
        end: (f32, f32),
        stops: &[paint::GradientStop],
        scale: f32,
    ) -> Option<Self> {
        Self::shaped(
            tile,
            repeat,
            (&paint::GradientShape::Linear, start, end),
            stops,
            scale,
        )
    }

    /// Like [`Self::new`] for any [`paint::GradientShape`]; `line` is the
    /// shape with the linear gradient line's start and end, which only a
    /// linear shape uses.
    pub(crate) fn shaped(
        tile: &paint::Rect,
        repeat: [bool; 2],
        line: (&paint::GradientShape, (f32, f32), (f32, f32)),
        stops: &[paint::GradientStop],
        scale: f32,
    ) -> Option<Self> {
        let (shape, start, end) = line;
        let edge = |value: f32| (value * scale).round();
        let (left, top) = (edge(tile.x), edge(tile.y));
        let (width, height) = (
            (edge(tile.right()) - left).max(1.0),
            (edge(tile.bottom()) - top).max(1.0),
        );
        let (dx, dy) = ((end.0 - start.0) * scale, (end.1 - start.1) * scale);
        let squared = dx * dx + dy * dy;
        let scaled = |point: (f32, f32)| (point.0 * scale, point.1 * scale);
        let geometry = match *shape {
            paint::GradientShape::Linear => {
                if squared <= 0.0 {
                    return None;
                }
                Geometry::Linear {
                    start: scaled(start),
                    step: (dx / squared, dy / squared),
                }
            }
            paint::GradientShape::Radial { center, radius } => {
                let radius = scaled(radius);
                // A zero radius is a hard edge at the center; keep the
                // division finite.
                Geometry::Radial {
                    center: scaled(center),
                    radius: (radius.0.max(1e-3), radius.1.max(1e-3)),
                }
            }
            paint::GradientShape::Conic {
                center,
                from_degrees,
            } => Geometry::Conic {
                center: scaled(center),
                from: from_degrees / 360.0,
            },
        };
        if !(tile.width > 0.0 && tile.height > 0.0) || stops.is_empty() {
            return None;
        }
        let stops = stops
            .iter()
            .map(|paint::GradientStop { offset, color }| {
                let alpha = f32::from(color.a);
                let channel = |value: u8| f32::from(value) * alpha / 255.0;
                (
                    *offset,
                    [channel(color.r), channel(color.g), channel(color.b), alpha],
                )
            })
            .collect();
        Some(Self {
            left,
            top,
            width,
            height,
            repeat,
            geometry,
            stops,
        })
    }

    /// The straight-alpha color at the center of device pixel `(x, y)`;
    /// transparent where no tile reaches.
    pub(crate) fn color_at(&self, x: u32, y: u32) -> [u8; 4] {
        let (x, y) = (x as f32 + 0.5 - self.left, y as f32 + 0.5 - self.top);
        let outside = |at: f32, size: f32, repeat: bool| !repeat && !(0.0..size).contains(&at);
        if outside(x, self.width, self.repeat[0]) || outside(y, self.height, self.repeat[1]) {
            return [0; 4];
        }
        let (x, y) = (x.rem_euclid(self.width), y.rem_euclid(self.height));
        let t = match self.geometry {
            Geometry::Linear { start, step } => (x - start.0) * step.0 + (y - start.1) * step.1,
            Geometry::Radial { center, radius } => {
                ((x - center.0) / radius.0).hypot((y - center.1) / radius.1)
            }
            Geometry::Conic { center, from } => {
                let turns = (x - center.0).atan2(center.1 - y) / std::f32::consts::TAU;
                (turns - from).rem_euclid(1.0)
            }
        };
        let [r, g, b, a] = self.premultiplied(t);
        if a <= 0.0 {
            return [0; 4];
        }
        let channel = |value: f32| (value * 255.0 / a).round() as u8;
        [channel(r), channel(g), channel(b), a.round() as u8]
    }

    /// The premultiplied color at fraction `t` of the gradient line. Colors
    /// are interpolated premultiplied (CSS Images 3 §3.4.2), and the first
    /// and last extend past the ends.
    fn premultiplied(&self, t: f32) -> [f32; 4] {
        let next = self.stops.partition_point(|(offset, _)| *offset <= t);
        if next == 0 {
            return self.stops[0].1;
        }
        let (low, from) = self.stops[next - 1];
        let Some(&(high, to)) = self.stops.get(next) else {
            return from;
        };
        let mix = (t - low) / (high - low);
        std::array::from_fn(|index| from[index] + (to[index] - from[index]) * mix)
    }
}

#[cfg(test)]
mod tests {
    use super::GradientTile;
    use paint::{Color, GradientShape, GradientStop, Rect};

    const RED: Color = color(255, 0, 0, 255);
    const BLUE: Color = color(0, 0, 255, 255);

    const fn color(r: u8, g: u8, b: u8, a: u8) -> Color {
        Color { r, g, b, a }
    }

    /// A left-to-right gradient in a tile `width` by 2 CSS pixels at `x`.
    fn tile(x: f32, width: f32, stops: &[(f32, Color)], scale: f32) -> GradientTile {
        repeating(x, width, stops, scale, true)
    }

    /// Like [`tile`], repeating horizontally only if `repeat`.
    fn repeating(
        x: f32,
        width: f32,
        stops: &[(f32, Color)],
        scale: f32,
        repeat: bool,
    ) -> GradientTile {
        let rect = Rect {
            x,
            y: 0.0,
            width,
            height: 2.0,
        };
        let stops: Vec<_> = stops
            .iter()
            .map(|&(offset, color)| GradientStop { offset, color })
            .collect();
        GradientTile::new(
            &rect,
            [repeat, true],
            (0.0, 0.0),
            (width, 0.0),
            &stops,
            scale,
        )
        .unwrap()
    }

    #[test]
    fn colors_interpolate_at_device_scale() {
        for (width, scale) in [(20.0, 1.0), (10.0, 2.0)] {
            let tile = tile(0.0, width, &[(0.0, RED), (1.0, BLUE)], scale);
            assert_eq!(tile.color_at(0, 0), [249, 0, 6, 255]);
            assert_eq!(tile.color_at(19, 0), [6, 0, 249, 255]);
        }
    }

    #[test]
    fn equal_offsets_make_a_hard_edge_and_ends_extend() {
        let stops = [(0.25, RED), (0.5, RED), (0.5, BLUE), (0.75, BLUE)];
        let tile = tile(0.0, 20.0, &stops, 1.0);
        for x in 0..20 {
            let expected = if x < 10 { RED } else { BLUE };
            assert_eq!(tile.color_at(x, 0)[0], expected.r, "x {x}");
        }
    }

    #[test]
    fn fades_to_transparent_keep_their_color() {
        let stops = [(0.0, RED), (1.0, color(0, 0, 0, 0))];
        let tile = tile(0.0, 20.0, &stops, 1.0);
        for x in 0..20 {
            assert_eq!(tile.color_at(x, 0)[..3], [255, 0, 0], "x {x}");
        }
        assert_eq!(tile.color_at(10, 0)[3], 121);
    }

    #[test]
    fn unrepeated_tiles_are_transparent_outside() {
        let tile = repeating(5.0, 10.0, &[(0.0, RED), (1.0, RED)], 1.0, false);
        for (x, alpha) in [(0, 0), (4, 0), (5, 255), (14, 255), (15, 0)] {
            assert_eq!(tile.color_at(x, 5)[3], alpha, "x {x}");
        }
    }

    /// A 20 by 20 CSS pixel tile with red at offset 0 and blue at 1.
    fn shaped(shape: GradientShape) -> GradientTile {
        let rect = Rect {
            x: 0.0,
            y: 0.0,
            width: 20.0,
            height: 20.0,
        };
        let stops = [
            GradientStop {
                offset: 0.0,
                color: RED,
            },
            GradientStop {
                offset: 1.0,
                color: BLUE,
            },
        ];
        GradientTile::shaped(
            &rect,
            [false, false],
            (&shape, (0.0, 0.0), (0.0, 0.0)),
            &stops,
            1.0,
        )
        .unwrap()
    }

    #[test]
    fn radial_gradients_run_from_the_center_outward() {
        let tile = shaped(GradientShape::Radial {
            center: (10.0, 10.0),
            radius: (10.0, 10.0),
        });
        // The center pixel is nearly red; the edge midpoint nearly blue.
        assert!(tile.color_at(10, 10)[0] > 225);
        assert!(tile.color_at(19, 10)[2] > 200);
        assert!(tile.color_at(10, 19)[2] > 200);
        // Same distance, same color.
        assert_eq!(tile.color_at(5, 10)[..3], tile.color_at(10, 5)[..3]);
    }

    #[test]
    fn conic_gradients_sweep_clockwise_from_the_top() {
        let tile = shaped(GradientShape::Conic {
            center: (10.0, 10.0),
            from_degrees: 0.0,
        });
        // Just right of straight up is the start (red); just left, the end
        // (blue); straight down is the halfway point.
        assert!(tile.color_at(11, 2)[0] > 240);
        assert!(tile.color_at(9, 2)[2] > 240);
        let bottom = tile.color_at(10, 17);
        assert!((i32::from(bottom[0]) - 128).abs() < 20, "{bottom:?}");
        // `from` rotates the start clockwise: a quarter turn puts it right.
        let rotated = shaped(GradientShape::Conic {
            center: (10.0, 10.0),
            from_degrees: 90.0,
        });
        assert!(rotated.color_at(17, 11)[0] > 240);
    }

    #[test]
    fn tiny_tiles_still_draw() {
        let tile = tile(0.0, 0.25, &[(0.0, RED), (1.0, RED)], 1.0);
        assert_eq!(tile.color_at(3, 0), [255, 0, 0, 255]);
    }

    #[test]
    fn tiles_repeat_outside_the_positioning_area() {
        let tile = tile(5.0, 10.0, &[(0.5, RED), (0.5, BLUE)], 1.0);
        for (x, expected) in [(0, BLUE), (4, BLUE), (5, RED), (10, BLUE), (15, RED)] {
            assert_eq!(tile.color_at(x, 0)[0], expected.r, "x {x}");
        }
    }
}
