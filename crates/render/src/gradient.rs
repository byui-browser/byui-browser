//! Linear gradient sampling.

/// A linear gradient tile in device pixels, sampled per pixel.
pub(crate) struct GradientTile {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
    /// Whether the tile repeats horizontally and vertically.
    repeat: [bool; 2],
    /// The gradient line's start, relative to the tile's top-left corner.
    start: (f32, f32),
    /// The gradient line's vector divided by its squared length, so a dot
    /// product with it gives the fraction along the line.
    step: (f32, f32),
    /// Offsets, never decreasing, with premultiplied colors from 0 to 255.
    stops: Vec<(f32, [f32; 4])>,
}

impl GradientTile {
    /// Converts a [`paint::DisplayItem::LinearGradient`] to device pixels at
    /// `scale`, snapping the tile's edges. A tile is at least one device
    /// pixel wide and tall unless it is empty. Returns `None` when there is
    /// nothing to draw.
    pub(crate) fn new(
        tile: &paint::Rect,
        repeat: [bool; 2],
        start: (f32, f32),
        end: (f32, f32),
        stops: &[paint::GradientStop],
        scale: f32,
    ) -> Option<Self> {
        let edge = |value: f32| (value * scale).round();
        let (left, top) = (edge(tile.x), edge(tile.y));
        let (width, height) = (
            (edge(tile.right()) - left).max(1.0),
            (edge(tile.bottom()) - top).max(1.0),
        );
        let (dx, dy) = ((end.0 - start.0) * scale, (end.1 - start.1) * scale);
        let squared = dx * dx + dy * dy;
        if !(tile.width > 0.0 && tile.height > 0.0 && squared > 0.0) || stops.is_empty() {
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
            start: (start.0 * scale, start.1 * scale),
            step: (dx / squared, dy / squared),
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
        let t = (x - self.start.0) * self.step.0 + (y - self.start.1) * self.step.1;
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
    use paint::{Color, GradientStop, Rect};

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
