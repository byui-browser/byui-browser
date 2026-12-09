//! Background layers and gradients (CSS Backgrounds 3 §2 and
//! CSS Images 3 §3 and §4).

use css::CssColor;
use css::values::{LengthContext, parse_calc_length_percentage, parse_number};

use crate::{BoxStyle, Edges, ImageKey, ImageMetrics, Rect, Size};

/// One computed background layer: an entry of `background-image` with the
/// matching entries of the other background lists.
///
/// Limitations: linear, radial, and conic gradients (and their `repeating-`
/// forms), `url()`, and `image-set()` images paint; `cross-fade()` does not.
/// `background-attachment` and `background-blend-mode` are not supported:
/// layers scroll with their box and blend normally. A `padding-box` or
/// `content-box` clip is rectangular even when the border box is rounded.
#[derive(Debug, Clone, PartialEq)]
pub struct BackgroundLayer {
    /// The image this layer draws.
    pub image: BackgroundImage,
    /// Where the first tile goes in the positioning area.
    pub position: BackgroundPosition,
    /// The size of one tile.
    pub size: BackgroundSize,
    /// Which directions tiles repeat in.
    pub repeat: BackgroundRepeat,
    /// The box the layer is positioned and sized in (`background-origin`).
    pub origin: BackgroundBox,
    /// The box the layer is painted within (`background-clip`).
    pub clip: BackgroundBox,
}

/// A `<visual-box>` of `background-origin` and `background-clip`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BackgroundBox {
    /// The border box.
    BorderBox,
    /// The padding box: the border box minus the border widths.
    #[default]
    PaddingBox,
    /// The content box: the padding box minus the padding.
    ContentBox,
}

impl BackgroundBox {
    /// This box of a box whose border box is `rect`, with `border` widths and
    /// `padding`, in the same coordinates as `rect`.
    pub fn of(self, rect: Rect, border: Edges, padding: Edges) -> Rect {
        let inset = |rect: Rect, edges: Edges| Rect {
            x: rect.x + edges.left,
            y: rect.y + edges.top,
            width: (rect.width - edges.horizontal()).max(0.0),
            height: (rect.height - edges.vertical()).max(0.0),
        };
        match self {
            Self::BorderBox => rect,
            Self::PaddingBox => inset(rect, border),
            Self::ContentBox => inset(inset(rect, border), padding),
        }
    }
}

/// A `url()` background image.
#[derive(Debug, Clone, PartialEq)]
pub struct UrlImage {
    /// The picture to draw: [`ImageKey::Src`] holding the URL as
    /// [`css::url_argument`] reads it from the computed value, unresolved.
    /// The embedder fetches the resolved URL and stores the picture under
    /// this key, like an `<img>`'s.
    pub key: ImageKey,
    /// The picture's natural size in CSS pixels, from the [`ImageMetrics`]
    /// layout ran with; `None` when it did not load, and the layer then
    /// draws nothing.
    pub natural: Option<Size>,
    /// Image pixels per CSS pixel: `1.0` for a plain `url()`, the chosen
    /// candidate's resolution for an `image-set()`. Layout divides the
    /// picture's natural size by it.
    pub density: f32,
}

/// A computed `background-position`: an offset per axis.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BackgroundPosition {
    /// The horizontal offset of the tile from the area's left edge.
    pub x: BackgroundLength,
    /// The vertical offset of the tile from the area's top edge.
    pub y: BackgroundLength,
}

/// A computed `<length-percentage>` of the background properties: a
/// percentage of some basis plus a length, which is what every length,
/// percentage, and linear `calc()` reduces to. `right 10px` is 100% minus
/// 10px, and `calc(100% - 10px)` is the same.
///
/// For a [`BackgroundPosition`] the basis is the space the tile leaves free,
/// for a [`BackgroundSize`] the positioning area, and for a [`ColorStop`]
/// the gradient line's length. `min()`, `max()`, and `clamp()` that involve
/// a percentage are not supported and invalidate the value.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BackgroundLength {
    /// Percentage of the basis, where `50.0` is half of it.
    pub percent: f32,
    /// Distance in CSS pixels added to the percentage.
    pub px: f32,
}

impl BackgroundLength {
    /// The length in CSS pixels for a `basis` CSS pixels long. For a
    /// position, `basis` is the space the tile leaves free, negative for
    /// tiles larger than the area.
    pub fn resolve(self, basis: f32) -> f32 {
        basis * self.percent / 100.0 + self.px
    }

    /// A length of `px` CSS pixels.
    pub const fn px(px: f32) -> Self {
        Self { percent: 0.0, px }
    }

    /// A length of `percent` percent of the basis.
    pub const fn percent(percent: f32) -> Self {
        Self { percent, px: 0.0 }
    }
}

/// A computed `background-size`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BackgroundSize {
    /// The smallest size that covers the area at the image's aspect ratio.
    Cover,
    /// The largest size that fits the area at the image's aspect ratio.
    Contain,
    /// A width and height; `None` is `auto`. Percentages are of the
    /// positioning area. Negative literals are invalid, and a `calc()` that
    /// resolves below zero is clamped to zero.
    Explicit {
        /// The tile's width.
        width: Option<BackgroundLength>,
        /// The tile's height.
        height: Option<BackgroundLength>,
    },
}

impl Default for BackgroundSize {
    fn default() -> Self {
        Self::Explicit {
            width: None,
            height: None,
        }
    }
}

/// A computed `background-repeat`.
///
/// Limitation: `space` and `round` are treated as `repeat`: tiles are
/// neither spread apart nor rescaled to fit a whole number of times.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackgroundRepeat {
    /// Whether tiles repeat horizontally.
    pub x: bool,
    /// Whether tiles repeat vertically.
    pub y: bool,
}

impl Default for BackgroundRepeat {
    fn default() -> Self {
        Self { x: true, y: true }
    }
}

/// The image of one [`BackgroundLayer`].
#[derive(Debug, Clone, PartialEq)]
pub enum BackgroundImage {
    /// `none`: the layer keeps its place in the list but draws nothing.
    None,
    /// A `linear-gradient()` or `repeating-linear-gradient()`.
    LinearGradient(LinearGradient),
    /// A `radial-gradient()` or `repeating-radial-gradient()`.
    RadialGradient(RadialGradient),
    /// A `conic-gradient()` or `repeating-conic-gradient()`.
    ConicGradient(ConicGradient),
    /// A `url()` image, drawn when the embedder loaded it.
    Url(UrlImage),
}

/// A computed `linear-gradient()`, independent of the box it fills. Resolve
/// it for a box with [`LinearGradient::line`] and [`LinearGradient::offsets`].
///
/// Limitations: color hints (a position with no color between two stops) and
/// interpolation methods such as `in oklab` are not supported and invalidate
/// the value. Animations do not interpolate between gradients. Colors are
/// limited to those of [`css::parse_color`], `transparent`, and
/// `currentcolor`.
#[derive(Debug, Clone, PartialEq)]
pub struct LinearGradient {
    /// Which way the gradient runs.
    pub direction: GradientDirection,
    /// At least two color stops, in source order. A stop written with two
    /// positions is stored as two stops.
    pub stops: Vec<ColorStop>,
    /// Whether this is a `repeating-linear-gradient()`: the stops from the
    /// first to the last repeat along the line in both directions.
    pub repeating: bool,
}

/// The shape of a [`RadialGradient`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RadialShape {
    /// A circle: both radii are equal.
    Circle,
    /// An ellipse with independent horizontal and vertical radii.
    Ellipse,
}

/// How far a [`RadialGradient`] extends, from its center.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RadialSize {
    /// A keyword: `closest-side`, `farthest-side`, `closest-corner`, or
    /// `farthest-corner` (the default).
    Extent(RadialExtent),
    /// Explicit radii. A circle uses `x` (a length, never a percentage) for
    /// both radii; an ellipse takes `x` as a percentage of the box width and
    /// `y` of its height.
    Lengths {
        /// The horizontal radius, or the circle's radius.
        x: BackgroundLength,
        /// The vertical radius; `None` for a circle.
        y: Option<BackgroundLength>,
    },
}

/// A `<radial-extent>` keyword.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RadialExtent {
    /// The nearest side of the box to the center.
    ClosestSide,
    /// The farthest side of the box from the center.
    FarthestSide,
    /// The nearest corner of the box to the center.
    ClosestCorner,
    /// The farthest corner of the box from the center.
    FarthestCorner,
}

/// A computed `radial-gradient()`, independent of the box it fills. Resolve
/// it for a box with [`RadialGradient::geometry`] and
/// [`RadialGradient::offsets`]. Limitations are those of [`LinearGradient`].
#[derive(Debug, Clone, PartialEq)]
pub struct RadialGradient {
    /// Circle or ellipse.
    pub shape: RadialShape,
    /// How far the gradient extends.
    pub size: RadialSize,
    /// The center, relative to the box's top-left corner; percentages are of
    /// the box's width and height.
    pub position: BackgroundPosition,
    /// At least two color stops. Positions are distances along the
    /// horizontal radius.
    pub stops: Vec<ColorStop>,
    /// Whether this is a `repeating-radial-gradient()`.
    pub repeating: bool,
}

/// A computed `conic-gradient()`. Limitations are those of
/// [`LinearGradient`].
#[derive(Debug, Clone, PartialEq)]
pub struct ConicGradient {
    /// The angle in degrees at which the first stop starts, clockwise from
    /// the top (`from <angle>`).
    pub from_degrees: f32,
    /// The center, relative to the box's top-left corner; percentages are of
    /// the box's width and height.
    pub position: BackgroundPosition,
    /// At least two color stops. Positions are percentages of a full turn
    /// (angles are converted); lengths are not valid.
    pub stops: Vec<ColorStop>,
    /// Whether this is a `repeating-conic-gradient()`.
    pub repeating: bool,
}

/// The direction of a [`LinearGradient`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GradientDirection {
    /// An angle in degrees: 0 points up and 90 points right.
    Angle(f32),
    /// `to <side> <side>`: toward a corner. The line through the box's center
    /// perpendicular to the gradient passes through the two adjacent corners.
    Corner {
        /// Whether the corner is on the right rather than the left.
        right: bool,
        /// Whether the corner is at the bottom rather than the top.
        bottom: bool,
    },
}

/// One color stop of a [`LinearGradient`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorStop {
    /// The stop's color, with `currentcolor` resolved.
    pub color: CssColor,
    /// Distance along the gradient line, a percentage of whose length is
    /// the basis. `None` places the stop automatically.
    pub position: Option<BackgroundLength>,
}

impl LinearGradient {
    /// The gradient line's start and end points for a `width` by `height` box
    /// in CSS pixels, relative to the box's top-left corner. The points may
    /// lie outside the box (CSS Images 3 §3.1).
    pub fn line(&self, width: f32, height: f32) -> ((f32, f32), (f32, f32)) {
        let (x, y) = match self.direction {
            GradientDirection::Angle(degrees) => {
                let (sin, cos) = degrees.to_radians().sin_cos();
                (sin, -cos)
            }
            GradientDirection::Corner { right, bottom } => {
                let diagonal = width.hypot(height).max(f32::MIN_POSITIVE);
                (
                    if right { height } else { -height } / diagonal,
                    if bottom { width } else { -width } / diagonal,
                )
            }
        };
        let half = ((width * x).abs() + (height * y).abs()) / 2.0;
        let (center_x, center_y) = (width / 2.0, height / 2.0);
        (
            (center_x - x * half, center_y - y * half),
            (center_x + x * half, center_y + y * half),
        )
    }

    /// Each stop's offset along a gradient line `length` CSS pixels long, as
    /// a fraction of that length, after the fixup of CSS Images 3 §3.4.3:
    /// missing positions are filled in and offsets never decrease. Offsets
    /// may be below 0 or above 1.
    pub fn offsets(&self, length: f32) -> Vec<f32> {
        stop_offsets(&self.stops, length)
    }

    /// Whether every stop is opaque, so the gradient hides what is below it.
    pub fn is_opaque(&self) -> bool {
        self.stops.iter().all(|stop| stop.color.a == 255)
    }
}

impl RadialGradient {
    /// The center and the `(horizontal, vertical)` radii, in CSS pixels
    /// relative to the box's top-left corner, for a `width` by `height` box
    /// (CSS Images 3 §3.2). A radius may be zero.
    pub fn geometry(&self, width: f32, height: f32) -> ((f32, f32), (f32, f32)) {
        let center = (
            self.position.x.resolve(width),
            self.position.y.resolve(height),
        );
        let (left, right) = (center.0.abs(), (width - center.0).abs());
        let (top, bottom) = (center.1.abs(), (height - center.1).abs());
        let circle = self.shape == RadialShape::Circle;
        let radii = match self.size {
            RadialSize::Lengths { x, y } => {
                let rx = x.resolve(width).max(0.0);
                if circle {
                    (rx, rx)
                } else {
                    (rx, y.map_or(rx, |y| y.resolve(height)).max(0.0))
                }
            }
            RadialSize::Extent(extent) => {
                let closest = matches!(
                    extent,
                    RadialExtent::ClosestSide | RadialExtent::ClosestCorner
                );
                let pick = |a: f32, b: f32| if closest { a.min(b) } else { a.max(b) };
                let (side_x, side_y) = (pick(left, right), pick(top, bottom));
                let corner = matches!(
                    extent,
                    RadialExtent::ClosestCorner | RadialExtent::FarthestCorner
                );
                match (circle, corner) {
                    (true, false) => {
                        let radius = pick(side_x, side_y);
                        (radius, radius)
                    }
                    (false, false) => (side_x, side_y),
                    (true, true) => {
                        let radius = side_x.hypot(side_y);
                        (radius, radius)
                    }
                    // The ellipse through the corner that keeps the aspect
                    // ratio of the matching side ellipse: its radii are the
                    // side radii times the square root of two.
                    (false, true) => (
                        side_x * std::f32::consts::SQRT_2,
                        side_y * std::f32::consts::SQRT_2,
                    ),
                }
            }
        };
        (center, radii)
    }

    /// Each stop's offset as a fraction of the horizontal radius `radius`
    /// CSS pixels long, fixed up like [`LinearGradient::offsets`].
    pub fn offsets(&self, radius: f32) -> Vec<f32> {
        stop_offsets(&self.stops, radius)
    }

    /// Whether every stop is opaque.
    pub fn is_opaque(&self) -> bool {
        self.stops.iter().all(|stop| stop.color.a == 255)
    }
}

impl ConicGradient {
    /// The center relative to the box's top-left corner, for a `width` by
    /// `height` box.
    pub fn center(&self, width: f32, height: f32) -> (f32, f32) {
        (
            self.position.x.resolve(width),
            self.position.y.resolve(height),
        )
    }

    /// Each stop's offset as a fraction of a full turn, fixed up like
    /// [`LinearGradient::offsets`].
    pub fn offsets(&self) -> Vec<f32> {
        stop_offsets(&self.stops, 1.0)
    }

    /// Whether every stop is opaque.
    pub fn is_opaque(&self) -> bool {
        self.stops.iter().all(|stop| stop.color.a == 255)
    }
}

/// Each of `stops`' offset along a gradient line `length` CSS pixels long,
/// after the fixup of CSS Images 3 §3.4.3.
fn stop_offsets(stops: &[ColorStop], length: f32) -> Vec<f32> {
    let last = stops.len().saturating_sub(1);
    let mut placed: Vec<Option<f32>> = stops
        .iter()
        .enumerate()
        .map(|(index, stop)| match stop.position {
            Some(BackgroundLength { percent, px }) => {
                Some(percent / 100.0 + px / length.max(f32::MIN_POSITIVE))
            }
            None if index == 0 => Some(0.0),
            None if index == last => Some(1.0),
            None => None,
        })
        .collect();
    let mut highest = f32::NEG_INFINITY;
    for offset in placed.iter_mut().flatten() {
        highest = highest.max(*offset);
        *offset = highest;
    }
    let mut offsets: Vec<f32> = Vec::with_capacity(placed.len());
    for index in 0..placed.len() {
        let offset = placed[index].unwrap_or_else(|| {
            // The first and last stops are always placed, so an unplaced
            // stop has neighbors to spread between.
            let previous = offsets.last().copied().unwrap_or(0.0);
            let (gap, next) = placed[index..]
                .iter()
                .enumerate()
                .find_map(|(gap, offset)| offset.map(|offset| (gap, offset)))
                .unwrap_or((1, previous));
            previous + (next - previous) / (gap + 1) as f32
        });
        offsets.push(offset);
    }
    offsets
}

impl BackgroundLayer {
    /// The first tile for a positioning area, in the same coordinates; it
    /// may be larger than `area` or lie outside it.
    ///
    /// Gradients have no natural size or aspect ratio, so `auto`, `cover`,
    /// and `contain` all take the area's size (CSS Images 3 §4.3). A `url()`
    /// image keeps its natural aspect ratio for `cover`, `contain`, and an
    /// `auto` side, and uses its natural size for `auto auto`; one that has
    /// not loaded has an empty tile.
    pub fn tile(&self, area: Rect) -> Rect {
        let natural = match &self.image {
            BackgroundImage::Url(image) => Some(
                image
                    .natural
                    .filter(|size| size.width > 0.0 && size.height > 0.0)
                    .unwrap_or_default(),
            ),
            _ => None,
        };
        let resolve_width = |width: BackgroundLength| width.resolve(area.width).max(0.0);
        let resolve_height = |height: BackgroundLength| height.resolve(area.height).max(0.0);
        let (width, height) = match (self.size, natural) {
            (_, Some(natural)) if natural.width <= 0.0 => (0.0, 0.0),
            (BackgroundSize::Cover | BackgroundSize::Contain, Some(natural)) => {
                let (x, y) = (area.width / natural.width, area.height / natural.height);
                let scale = if self.size == BackgroundSize::Cover {
                    x.max(y)
                } else {
                    x.min(y)
                };
                (natural.width * scale, natural.height * scale)
            }
            (BackgroundSize::Explicit { width, height }, Some(natural)) => {
                let ratio = natural.width / natural.height;
                match (width.map(resolve_width), height.map(resolve_height)) {
                    (Some(width), Some(height)) => (width, height),
                    (Some(width), None) => (width, width / ratio),
                    (None, Some(height)) => (height * ratio, height),
                    (None, None) => (natural.width, natural.height),
                }
            }
            (BackgroundSize::Cover | BackgroundSize::Contain, None) => (area.width, area.height),
            (BackgroundSize::Explicit { width, height }, None) => (
                width.map_or(area.width, resolve_width),
                height.map_or(area.height, resolve_height),
            ),
        };
        Rect {
            x: area.x + self.position.x.resolve(area.width - width),
            y: area.y + self.position.y.resolve(area.height - height),
            width,
            height,
        }
    }

    /// The layer with `change` applied to each of its gradient's colors.
    pub(crate) fn map_colors(&self, change: impl Fn(CssColor) -> CssColor) -> Self {
        let mut layer = self.clone();
        let stops = match &mut layer.image {
            BackgroundImage::LinearGradient(gradient) => Some(&mut gradient.stops),
            BackgroundImage::RadialGradient(gradient) => Some(&mut gradient.stops),
            BackgroundImage::ConicGradient(gradient) => Some(&mut gradient.stops),
            BackgroundImage::None | BackgroundImage::Url(_) => None,
        };
        for stop in stops.into_iter().flatten() {
            stop.color = change(stop.color);
        }
        layer
    }
}

impl BoxStyle {
    /// The background positioning area (the padding box) of a box with this
    /// style and border box `rect`, in the same coordinates as `rect`.
    pub fn background_area(&self, rect: Rect) -> Rect {
        let border = self.border_width;
        Rect {
            x: rect.x + border.left,
            y: rect.y + border.top,
            width: (rect.width - border.horizontal()).max(0.0),
            height: (rect.height - border.vertical()).max(0.0),
        }
    }
}

/// Whether any of `layers` has an image other than `none`.
pub(crate) fn has_image(layers: &[BackgroundLayer]) -> bool {
    layers
        .iter()
        .any(|layer| layer.image != BackgroundImage::None)
}

/// Builds the layers of `images`, taking each one's position, size, and
/// repeat from the computed longhand values. A list shorter than `images`
/// repeats; a missing or invalid one uses the initial value.
pub(crate) fn build_layers(
    images: Vec<BackgroundImage>,
    get: impl Fn(&str) -> Option<String>,
    context: &LengthContext,
) -> Vec<BackgroundLayer> {
    fn list<T: Default>(
        property: &str,
        value: Option<String>,
        parse: impl Fn(&[&str]) -> Option<T>,
    ) -> Vec<T> {
        let Some(value) = value else {
            return vec![T::default()];
        };
        let lower = value.to_ascii_lowercase();
        let parsed: Option<Vec<T>> = split(&lower, ',')
            .into_iter()
            .map(|entry| parse(&split(entry, ' ')))
            .collect();
        parsed.unwrap_or_else(|| {
            if !matches!(
                lower.as_str(),
                "initial" | "inherit" | "unset" | "revert" | "revert-layer"
            ) {
                log::debug!("ignoring invalid {property} value {value:?}; using the initial value");
            }
            vec![T::default()]
        })
    }
    let from = |property: &str| get(property);
    let positions = list(
        "background-position",
        from("background-position"),
        |tokens| parse_position(tokens, context),
    );
    let sizes = list("background-size", from("background-size"), |tokens| {
        parse_size(tokens, context)
    });
    let repeats = list("background-repeat", from("background-repeat"), parse_repeat);
    let origins = list("background-origin", from("background-origin"), parse_box);
    let clips = list("background-clip", from("background-clip"), |tokens| {
        Some(Clip(parse_box(tokens)?))
    });
    images
        .into_iter()
        .enumerate()
        .map(|(index, image)| BackgroundLayer {
            image,
            position: positions[index % positions.len()],
            size: sizes[index % sizes.len()],
            repeat: repeats[index % repeats.len()],
            origin: origins[index % origins.len()],
            clip: clips[index % clips.len()].0,
        })
        .collect()
}

/// A `background-clip` value, whose initial value is `border-box` where
/// `background-origin`'s is `padding-box`.
struct Clip(BackgroundBox);

impl Default for Clip {
    fn default() -> Self {
        Self(BackgroundBox::BorderBox)
    }
}

/// The box a `background-clip` list clips the background color to: its
/// last (bottom layer's) entry. `None` when an entry is not a box keyword.
pub(crate) fn parse_color_clip(value: &str) -> Option<BackgroundBox> {
    let lower = value.to_ascii_lowercase();
    let mut last = None;
    for entry in split(&lower, ',') {
        last = Some(parse_box(&split(entry, ' '))?);
    }
    last
}

/// Parses one lowercase `<visual-box>`.
fn parse_box(tokens: &[&str]) -> Option<BackgroundBox> {
    Some(match tokens {
        ["border-box"] => BackgroundBox::BorderBox,
        ["padding-box"] => BackgroundBox::PaddingBox,
        ["content-box"] => BackgroundBox::ContentBox,
        _ => return None,
    })
}

/// Fills in the natural size of every `url()` layer from `images`.
pub(crate) fn resolve_images(
    layers: &[BackgroundLayer],
    images: &dyn ImageMetrics,
) -> Option<Vec<BackgroundLayer>> {
    if !layers
        .iter()
        .any(|layer| matches!(layer.image, BackgroundImage::Url(_)))
    {
        return None;
    }
    Some(
        layers
            .iter()
            .map(|layer| {
                let mut layer = layer.clone();
                if let BackgroundImage::Url(image) = &mut layer.image {
                    image.natural = images.natural_size(&image.key).map(|size| Size {
                        width: size.width / image.density,
                        height: size.height / image.density,
                    });
                }
                layer
            })
            .collect(),
    )
}

/// Parses a lowercase `<length-percentage>`: a length, a percentage, or a
/// `calc()`, `min()`, `max()`, or `clamp()` that reduces to a percentage
/// plus a length. `css::validate` accepts the same tokens.
pub(crate) fn parse_length(token: &str, context: &LengthContext) -> Option<BackgroundLength> {
    if !token.contains('(') {
        if let Some(percent) = css::values::parse_percentage(token) {
            return Some(BackgroundLength::percent(percent));
        }
        return Some(BackgroundLength::px(
            css::values::parse_length(token)?.to_px(context),
        ));
    }
    let (px, percent) = parse_calc_length_percentage(token, context)?;
    Some(BackgroundLength { percent, px })
}

/// Parses one lowercase `background-position` of one to four components.
fn parse_position(tokens: &[&str], context: &LengthContext) -> Option<BackgroundPosition> {
    let offset = |token: &str| parse_length(token, context);
    let keyword = |token: &str, start: &str, end: &str| {
        let percent = match token {
            "center" => 50.0,
            _ if token == start => 0.0,
            _ if token == end => 100.0,
            _ => return None,
        };
        Some(BackgroundLength::percent(percent))
    };
    let x = |token: &str| keyword(token, "left", "right");
    let y = |token: &str| keyword(token, "top", "bottom");
    let center = BackgroundLength::percent(50.0);
    match tokens {
        [one] => {
            if let Some(y) = y(one).filter(|_| *one != "center") {
                return Some(BackgroundPosition { x: center, y });
            }
            let x = x(one).or_else(|| offset(one))?;
            Some(BackgroundPosition { x, y: center })
        }
        [first, second] => {
            // Two keywords may come in either order; otherwise x is first.
            if let (Some(y), Some(x)) = (y(first), x(second)) {
                return Some(BackgroundPosition { x, y });
            }
            Some(BackgroundPosition {
                x: x(first).or_else(|| offset(first))?,
                y: y(second).or_else(|| offset(second))?,
            })
        }
        [_, _, _] | [_, _, _, _] => {
            // Two keywords, each but `center` optionally followed by an
            // offset from that edge.
            let mut sides: Vec<(&str, Option<BackgroundLength>)> = Vec::new();
            for token in tokens {
                match offset(token) {
                    Some(length) => {
                        let (side, offset) = sides.last_mut()?;
                        if offset.is_some() || *side == "center" {
                            return None;
                        }
                        *offset = Some(length);
                    }
                    None => sides.push((token, None)),
                }
            }
            let [first, second] = sides.as_slice() else {
                return None;
            };
            let edge = |(side, offset): (&str, Option<BackgroundLength>), start, end| {
                let position = keyword(side, start, end)?;
                let sign = if side == end { -1.0 } else { 1.0 };
                let offset = offset.unwrap_or_default();
                Some(BackgroundLength {
                    percent: position.percent + sign * offset.percent,
                    px: sign * offset.px,
                })
            };
            let pair = |x, y| {
                Some(BackgroundPosition {
                    x: edge(x, "left", "right")?,
                    y: edge(y, "top", "bottom")?,
                })
            };
            pair(*first, *second).or_else(|| pair(*second, *first))
        }
        _ => None,
    }
}

/// Parses one lowercase `background-size`.
fn parse_size(tokens: &[&str], context: &LengthContext) -> Option<BackgroundSize> {
    let length = |token: &str| {
        if token == "auto" {
            return Some(None);
        }
        let length = parse_length(token, context)?;
        // Negative literals are invalid; a `calc()` is clamped when used.
        let negative = !token.contains('(') && (length.px < 0.0 || length.percent < 0.0);
        (!negative).then_some(Some(length))
    };
    Some(match tokens {
        ["cover"] => BackgroundSize::Cover,
        ["contain"] => BackgroundSize::Contain,
        [width] => BackgroundSize::Explicit {
            width: length(width)?,
            height: None,
        },
        [width, height] => BackgroundSize::Explicit {
            width: length(width)?,
            height: length(height)?,
        },
        _ => return None,
    })
}

/// Parses one lowercase `background-repeat`. `space` and `round` repeat.
fn parse_repeat(tokens: &[&str]) -> Option<BackgroundRepeat> {
    let axis = |token: &str| match token {
        "repeat" | "space" | "round" => Some(true),
        "no-repeat" => Some(false),
        _ => None,
    };
    let (x, y) = match tokens {
        ["repeat-x"] => (true, false),
        ["repeat-y"] => (false, true),
        [both] => (axis(both)?, axis(both)?),
        [x, y] => (axis(x)?, axis(y)?),
        _ => return None,
    };
    Some(BackgroundRepeat { x, y })
}

/// Parses a computed `background-image` list, first (topmost) layer first.
///
/// Returns `None` when any layer is invalid or unsupported, which makes the
/// whole declaration invalid.
pub(crate) fn parse_background_image(
    value: &str,
    context: &LengthContext,
    current_color: CssColor,
) -> Option<Vec<BackgroundImage>> {
    split(value, ',')
        .into_iter()
        .map(|layer| parse_image(layer, context, current_color, 1.0))
        .collect()
}

/// Parses one `<image>`; `density` is the resolution of an enclosing
/// `image-set()` candidate.
fn parse_image(
    layer: &str,
    context: &LengthContext,
    current_color: CssColor,
    density: f32,
) -> Option<BackgroundImage> {
    if layer.eq_ignore_ascii_case("none") {
        return Some(BackgroundImage::None);
    }
    if function(layer, "url").is_some() {
        return Some(match css::url_argument(layer) {
            Some(url) => BackgroundImage::Url(UrlImage {
                key: ImageKey::Src(url),
                natural: None,
                density,
            }),
            None => BackgroundImage::None,
        });
    }
    if let Some((image, density)) = css::image_set_choice(layer) {
        return parse_image(&image, context, current_color, density);
    }
    let (name, arguments) = layer.split_once('(')?;
    let arguments = arguments.strip_suffix(')')?;
    let name = name.to_ascii_lowercase();
    let (kind, repeating) = match name.strip_prefix("repeating-") {
        Some(kind) => (kind, true),
        None => (name.as_str(), false),
    };
    let mut parts = split(arguments, ',');
    Some(match kind {
        "linear-gradient" => {
            let mut direction = GradientDirection::Angle(180.0);
            if let Some(parsed) = parse_direction(parts.first()?) {
                direction = parsed;
                parts.remove(0);
            }
            BackgroundImage::LinearGradient(LinearGradient {
                direction,
                stops: parse_stops(&parts, context, current_color, false)?,
                repeating,
            })
        }
        "radial-gradient" => {
            let (shape, size, position) = match parse_radial_prelude(parts.first()?, context) {
                Some(prelude) => {
                    parts.remove(0);
                    prelude
                }
                None => (
                    RadialShape::Ellipse,
                    RadialSize::Extent(RadialExtent::FarthestCorner),
                    CENTER,
                ),
            };
            BackgroundImage::RadialGradient(RadialGradient {
                shape,
                size,
                position,
                stops: parse_stops(&parts, context, current_color, false)?,
                repeating,
            })
        }
        "conic-gradient" => {
            let (from_degrees, position) = match parse_conic_prelude(parts.first()?, context) {
                Some(prelude) => {
                    parts.remove(0);
                    prelude
                }
                None => (0.0, CENTER),
            };
            BackgroundImage::ConicGradient(ConicGradient {
                from_degrees,
                position,
                stops: parse_stops(&parts, context, current_color, true)?,
                repeating,
            })
        }
        _ => return None,
    })
}

/// The center of a box: the default position of radial and conic gradients.
const CENTER: BackgroundPosition = BackgroundPosition {
    x: BackgroundLength::percent(50.0),
    y: BackgroundLength::percent(50.0),
};

/// The arguments of `text` when it is a call of the function `name`.
pub(crate) fn function<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let (called, rest) = text.split_once('(')?;
    let arguments = rest.strip_suffix(')')?;
    called.eq_ignore_ascii_case(name).then_some(arguments)
}

/// Splits a lowercase gradient prelude at `at` into what precedes it and the
/// position tokens after it.
fn split_at_position<'a>(tokens: &'a [&'a str]) -> (&'a [&'a str], Option<&'a [&'a str]>) {
    match tokens.iter().position(|token| *token == "at") {
        Some(at) => (&tokens[..at], Some(&tokens[at + 1..])),
        None => (tokens, None),
    }
}

/// Parses `[<shape> || <size>]? [at <position>]?` of a `radial-gradient()`.
/// `None` when `text` is not such a prelude (it is a color stop).
fn parse_radial_prelude(
    text: &str,
    context: &LengthContext,
) -> Option<(RadialShape, RadialSize, BackgroundPosition)> {
    let lower = text.to_ascii_lowercase();
    let tokens = split(&lower, ' ');
    let (head, position) = split_at_position(&tokens);
    if head.is_empty() && position.is_none() {
        return None;
    }
    let position = match position {
        Some(tokens) => parse_position(tokens, context)?,
        None => CENTER,
    };
    let (mut shape, mut extent, mut lengths) = (None, None, Vec::new());
    for token in head {
        match *token {
            "circle" if shape.is_none() => shape = Some(RadialShape::Circle),
            "ellipse" if shape.is_none() => shape = Some(RadialShape::Ellipse),
            "closest-side" | "farthest-side" | "closest-corner" | "farthest-corner"
                if extent.is_none() && lengths.is_empty() =>
            {
                extent = Some(match *token {
                    "closest-side" => RadialExtent::ClosestSide,
                    "farthest-side" => RadialExtent::FarthestSide,
                    "closest-corner" => RadialExtent::ClosestCorner,
                    _ => RadialExtent::FarthestCorner,
                });
            }
            _ if extent.is_none() => {
                let length = parse_length(token, context)?;
                if length.px < 0.0 || length.percent < 0.0 {
                    return None;
                }
                lengths.push(length);
            }
            _ => return None,
        }
    }
    let (shape, size) = match (shape, extent, lengths.as_slice()) {
        (shape, Some(extent), []) => (
            shape.unwrap_or(RadialShape::Ellipse),
            RadialSize::Extent(extent),
        ),
        (shape, None, []) => (
            shape.unwrap_or(RadialShape::Ellipse),
            RadialSize::Extent(RadialExtent::FarthestCorner),
        ),
        (shape, None, [x]) if shape != Some(RadialShape::Ellipse) && x.percent == 0.0 => {
            (RadialShape::Circle, RadialSize::Lengths { x: *x, y: None })
        }
        (shape, None, [x, y]) if shape != Some(RadialShape::Circle) => (
            RadialShape::Ellipse,
            RadialSize::Lengths { x: *x, y: Some(*y) },
        ),
        _ => return None,
    };
    Some((shape, size, position))
}

/// Parses `[from <angle>]? [at <position>]?` of a `conic-gradient()`.
fn parse_conic_prelude(text: &str, context: &LengthContext) -> Option<(f32, BackgroundPosition)> {
    let lower = text.to_ascii_lowercase();
    let tokens = split(&lower, ' ');
    let (head, position) = split_at_position(&tokens);
    let from = match head {
        [] => 0.0,
        ["from", angle] => parse_angle(angle)?,
        _ => return None,
    };
    let position = match position {
        Some(tokens) => parse_position(tokens, context)?,
        None if head.is_empty() => return None,
        None => CENTER,
    };
    Some((from, position))
}

/// Parses color stops: `<color> <position>{0,2}` or the position first.
/// Conic stops take angles or percentages of a turn; others lengths or
/// percentages.
fn parse_stops(
    parts: &[&str],
    context: &LengthContext,
    current_color: CssColor,
    conic: bool,
) -> Option<Vec<ColorStop>> {
    if parts.len() < 2 {
        return None;
    }
    let position = |token: &str| -> Option<BackgroundLength> {
        if !conic {
            return parse_length(token, context);
        }
        match css::values::parse_percentage(token) {
            Some(percent) => Some(BackgroundLength::percent(percent)),
            None => parse_angle(token).map(|degrees| BackgroundLength::percent(degrees / 3.6)),
        }
    };
    let mut stops = Vec::with_capacity(parts.len());
    for part in parts {
        let tokens = split(part, ' ');
        if tokens.len() > 3 {
            return None;
        }
        // The color may come before or after the positions.
        let (color, positions) = match parse_stop_color(tokens.first()?, current_color) {
            Some(color) => (color, &tokens[1..]),
            None => {
                let (color, positions) = tokens.split_last()?;
                (parse_stop_color(color, current_color)?, positions)
            }
        };
        if positions.is_empty() {
            stops.push(ColorStop {
                color,
                position: None,
            });
        }
        for token in positions {
            stops.push(ColorStop {
                color,
                position: Some(position(token)?),
            });
        }
    }
    Some(stops)
}

/// Parses a dimensioned `<angle>` or the legacy unitless zero, in degrees.
fn parse_angle(text: &str) -> Option<f32> {
    // `grad` is tried before `rad`, which it ends with.
    for (unit, degrees) in [
        ("deg", 1.0),
        ("grad", 0.9),
        ("rad", 180.0 / std::f32::consts::PI),
        ("turn", 360.0),
    ] {
        if let Some(number) = text.strip_suffix(unit) {
            return parse_number(number).map(|number| number * degrees);
        }
    }
    (parse_number(text) == Some(0.0)).then_some(0.0)
}

/// Parses a stop's color, resolving `currentcolor` to `current_color`.
fn parse_stop_color(token: &str, current_color: CssColor) -> Option<CssColor> {
    if token.eq_ignore_ascii_case("currentcolor") {
        Some(current_color)
    } else if token.eq_ignore_ascii_case("transparent") {
        Some(CssColor {
            r: 0,
            g: 0,
            b: 0,
            a: 0,
        })
    } else {
        css::parse_color(token)
    }
}

/// Parses an `<angle>`, the legacy unitless zero, or `to <side-or-corner>`.
fn parse_direction(text: &str) -> Option<GradientDirection> {
    let lower = text.to_ascii_lowercase();
    let tokens = split(&lower, ' ');
    if let ["to", sides @ ..] = tokens.as_slice() {
        let degrees = match sides {
            ["top"] => 0.0,
            ["right"] => 90.0,
            ["bottom"] => 180.0,
            ["left"] => 270.0,
            [a, b] => {
                let (right, bottom) = match (*a, *b) {
                    (x @ ("left" | "right"), y @ ("top" | "bottom"))
                    | (y @ ("top" | "bottom"), x @ ("left" | "right")) => {
                        (x == "right", y == "bottom")
                    }
                    _ => return None,
                };
                return Some(GradientDirection::Corner { right, bottom });
            }
            _ => return None,
        };
        return Some(GradientDirection::Angle(degrees));
    }
    // `grad` is tried before `rad`, which it ends with.
    for (unit, degrees) in [
        ("deg", 1.0),
        ("grad", 0.9),
        ("rad", 180.0 / std::f32::consts::PI),
        ("turn", 360.0),
    ] {
        if let Some(number) = lower.strip_suffix(unit) {
            return parse_number(number).map(|number| GradientDirection::Angle(number * degrees));
        }
    }
    (parse_number(&lower) == Some(0.0)).then_some(GradientDirection::Angle(0.0))
}

/// Splits `text` on `separator` outside parentheses and quotes. A space
/// separator splits on runs of white space; a comma keeps empty parts, which
/// no parser above accepts.
pub(crate) fn split(text: &str, separator: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0_usize;
    let mut quote = None;
    let mut start = 0;
    for (index, character) in text.char_indices() {
        match (quote, character) {
            (Some(open), _) if open == character => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(character),
            (None, '(') => depth += 1,
            (None, ')') => depth = depth.saturating_sub(1),
            _ if depth == 0
                && (character == separator
                    || (separator == ' ' && character.is_ascii_whitespace())) =>
            {
                parts.push(text[start..index].trim());
                start = index + character.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(text[start..].trim());
    if separator == ' ' {
        parts.retain(|part| !part.is_empty());
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    const GREEN: CssColor = CssColor {
        r: 0,
        g: 128,
        b: 0,
        a: 255,
    };

    const CONTEXT: LengthContext = LengthContext {
        font_size: 10.0,
        root_font_size: 16.0,
        viewport_width: 800.0,
        viewport_height: 600.0,
    };

    fn parse(value: &str) -> Option<Vec<BackgroundImage>> {
        parse_background_image(value, &CONTEXT, GREEN)
    }

    /// The layers of `count` gradients with the given longhand values.
    fn layers(count: usize, longhands: &[(&str, &str)]) -> Vec<BackgroundLayer> {
        let images = vec![BackgroundImage::None; count];
        let get = |property: &str| {
            longhands
                .iter()
                .find(|(name, _)| *name == property)
                .map(|(_, value)| (*value).to_owned())
        };
        build_layers(images, get, &CONTEXT)
    }

    /// The tile of a layer with these values in a 100 by 50 area at (10, 20),
    /// as `[x, y, width, height]`.
    fn tile(position: &str, size: &str) -> [f32; 4] {
        let longhands = [("background-position", position), ("background-size", size)];
        let tile = layers(1, &longhands)[0].tile(Rect {
            x: 10.0,
            y: 20.0,
            width: 100.0,
            height: 50.0,
        });
        [tile.x, tile.y, tile.width, tile.height]
    }

    #[test]
    fn sizes_resolve_against_the_area() {
        for (size, expected) in [
            ("auto", [100.0, 50.0]),
            ("COVER", [100.0, 50.0]),
            ("contain", [100.0, 50.0]),
            ("20px", [20.0, 50.0]),
            ("auto 50%", [100.0, 25.0]),
            ("2em 10%", [20.0, 5.0]),
            ("200% 0", [200.0, 0.0]),
            ("calc(50% + 5px) calc(1em - 20%)", [55.0, 0.0]),
            // Invalid values leave `auto`.
            ("-1px", [100.0, 50.0]),
            ("10px cover", [100.0, 50.0]),
            ("1px 2px 3px", [100.0, 50.0]),
        ] {
            assert_close(&tile("0 0", size)[2..], &expected);
        }
    }

    #[test]
    fn positions_take_one_to_four_components() {
        // A 20 by 10 tile leaves 80 by 40 free.
        for (position, expected) in [
            ("0% 0%", [10.0, 20.0]),
            ("center", [50.0, 40.0]),
            ("right", [90.0, 40.0]),
            ("bottom", [50.0, 60.0]),
            ("5px", [15.0, 40.0]),
            ("25% 75%", [30.0, 50.0]),
            ("-5px 1em", [5.0, 30.0]),
            ("bottom right", [90.0, 60.0]),
            ("center left", [10.0, 40.0]),
            ("top center", [50.0, 20.0]),
            ("left 5px", [10.0, 25.0]),
            ("right 5px bottom 10%", [85.0, 56.0]),
            ("bottom 5px right", [90.0, 55.0]),
            ("center top 5px", [50.0, 25.0]),
            ("calc(100% - 10px) 0", [80.0, 20.0]),
            ("right calc(10% + 2px) top", [80.0, 20.0]),
            // Invalid values leave `0% 0%`.
            ("top 5px", [10.0, 20.0]),
            ("5px left", [10.0, 20.0]),
            ("left right", [10.0, 20.0]),
            ("center 5px top", [10.0, 20.0]),
            ("left 1px 2px", [10.0, 20.0]),
            ("left 1px right 2px", [10.0, 20.0]),
            ("banana", [10.0, 20.0]),
            ("calc(5)", [10.0, 20.0]),
        ] {
            assert_close(&tile(position, "20px 10px")[..2], &expected);
        }
        // Percentages move tiles larger than the area the other way.
        assert_close(&tile("100% 0", "200px 50px")[..2], &[-90.0, 20.0]);
    }

    #[test]
    fn repeats_set_each_axis() {
        for (value, x, y) in [
            ("repeat", true, true),
            ("no-repeat", false, false),
            ("Repeat-X", true, false),
            ("repeat-y", false, true),
            ("no-repeat repeat", false, true),
            ("space no-repeat", true, false),
            ("no-repeat round", false, true),
            // Invalid values leave `repeat`.
            ("repeat-x repeat", true, true),
            ("banana", true, true),
        ] {
            let layer = &layers(1, &[("background-repeat", value)])[0];
            assert_eq!(layer.repeat, BackgroundRepeat { x, y }, "{value}");
        }
    }

    #[test]
    fn short_lists_repeat_and_long_lists_are_cut() {
        let longhands = [
            ("background-repeat", "repeat-x, repeat-y"),
            ("background-size", "1px, 2px, 3px, 4px"),
        ];
        let layers = layers(3, &longhands);
        let repeats: Vec<_> = layers.iter().map(|layer| layer.repeat.x).collect();
        assert_eq!(repeats, [true, false, true]);
        assert_eq!(layers.len(), 3);
        assert_eq!(
            layers[2].size,
            BackgroundSize::Explicit {
                width: Some(BackgroundLength::px(3.0)),
                height: None
            }
        );
    }

    fn gradient(arguments: &str) -> LinearGradient {
        match parse(&format!("linear-gradient({arguments})"))
            .as_deref()
            .and_then(<[_]>::first)
        {
            Some(BackgroundImage::LinearGradient(gradient)) => gradient.clone(),
            other => panic!("{arguments}: {other:?}"),
        }
    }

    #[track_caller]
    fn assert_close(actual: &[f32], expected: &[f32]) {
        assert_eq!(actual.len(), expected.len());
        assert!(
            actual
                .iter()
                .zip(expected)
                .all(|(a, b)| (a - b).abs() < 0.001),
            "{actual:?} is not about {expected:?}"
        );
    }

    #[test]
    fn directions_parse_to_angles_and_corners() {
        for (text, expected) in [
            ("red, blue", 180.0),
            ("45deg, red, blue", 45.0),
            ("-0.25turn, red, blue", -90.0),
            ("100grad, red, blue", 90.0),
            ("3.14159265rad, red, blue", 180.0),
            ("0, red, blue", 0.0),
            ("to top, red, blue", 0.0),
            ("TO Right, red, blue", 90.0),
            ("to bottom, red, blue", 180.0),
            ("to left, red, blue", 270.0),
        ] {
            match gradient(text).direction {
                GradientDirection::Angle(degrees) => assert_close(&[degrees], &[expected]),
                other => panic!("{text}: {other:?}"),
            }
        }
        assert_eq!(
            gradient("to right top, red, blue").direction,
            GradientDirection::Corner {
                right: true,
                bottom: false
            }
        );
    }

    #[test]
    fn stops_take_lengths_percentages_and_special_colors() {
        let stops =
            gradient("currentColor, transparent 2em, 30% rgba(1, 2, 3, 0.5), red 40% 50px").stops;
        let positions: Vec<_> = stops.iter().map(|stop| stop.position).collect();
        assert_eq!(
            positions,
            [
                None,
                Some(BackgroundLength::px(20.0)),
                Some(BackgroundLength::percent(30.0)),
                Some(BackgroundLength::percent(40.0)),
                Some(BackgroundLength::px(50.0)),
            ]
        );
        assert_eq!(stops[0].color, GREEN);
        assert_eq!(stops[1].color.a, 0);
        assert_eq!(stops[2].color.a, 128);
        assert_eq!(stops[3].color, stops[4].color);
        let calc = gradient("red calc(50% - 10px), blue").stops[0].position;
        assert_eq!(
            calc,
            Some(BackgroundLength {
                percent: 50.0,
                px: -10.0
            })
        );
        assert_close(
            &gradient("red calc(50% - 10px), blue").offsets(100.0),
            &[0.4, 1.0],
        );
    }

    #[test]
    fn url_images_keep_their_natural_size_and_ratio() {
        let area = Rect {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 50.0,
        };
        let tile = |size: &str, natural: Option<Size>| {
            let mut layer = layers(1, &[("background-size", size)]).remove(0);
            layer.image = BackgroundImage::Url(UrlImage {
                key: ImageKey::Src("a.png".into()),
                natural,
                density: 1.0,
            });
            let tile = layer.tile(area);
            [tile.width, tile.height]
        };
        let natural = Some(Size {
            width: 20.0,
            height: 10.0,
        });
        assert_eq!(tile("auto", natural), [20.0, 10.0]);
        assert_eq!(tile("40px", natural), [40.0, 20.0]);
        assert_eq!(tile("auto 5px", natural), [10.0, 5.0]);
        assert_eq!(tile("10px 10px", natural), [10.0, 10.0]);
        assert_eq!(tile("contain", natural), [100.0, 50.0]);
        let tall = Some(Size {
            width: 10.0,
            height: 20.0,
        });
        assert_eq!(tile("contain", tall), [25.0, 50.0]);
        assert_eq!(tile("cover", tall), [100.0, 200.0]);
        // Not loaded: nothing to tile.
        assert_eq!(tile("auto", None), [0.0, 0.0]);
        assert_eq!(tile("cover", None), [0.0, 0.0]);
    }

    #[test]
    fn origin_and_clip_lists_parse_with_their_own_initial_values() {
        let defaults = layers(2, &[]);
        assert_eq!(defaults[0].origin, BackgroundBox::PaddingBox);
        assert_eq!(defaults[0].clip, BackgroundBox::BorderBox);
        let set = layers(
            2,
            &[
                ("background-origin", "content-box, border-box"),
                ("background-clip", "padding-box"),
            ],
        );
        assert_eq!(set[0].origin, BackgroundBox::ContentBox);
        assert_eq!(set[1].origin, BackgroundBox::BorderBox);
        assert_eq!(set[1].clip, BackgroundBox::PaddingBox);
        let rect = Rect {
            x: 0.0,
            y: 0.0,
            width: 50.0,
            height: 40.0,
        };
        let edges = |size| crate::Edges {
            top: size,
            right: size,
            bottom: size,
            left: size,
        };
        let content = BackgroundBox::ContentBox.of(rect, edges(2.0), edges(3.0));
        assert_eq!([content.x, content.width], [5.0, 40.0]);
    }

    #[test]
    fn layers_keep_their_order_and_places() {
        let images = parse("none, url(\"a,b).png\"), linear-gradient(red, blue)").unwrap();
        assert_eq!(images.len(), 3);
        assert_eq!(images[0], BackgroundImage::None);
        assert_eq!(
            images[1],
            BackgroundImage::Url(UrlImage {
                key: ImageKey::Src("a,b).png".into()),
                natural: None,
                density: 1.0,
            })
        );
        assert!(matches!(images[2], BackgroundImage::LinearGradient(_)));
        assert!(has_image(&build_layers(images, |_| None, &CONTEXT)));
        let none = parse("none, none").unwrap();
        assert!(!has_image(&build_layers(none, |_| None, &CONTEXT)));
    }

    #[test]
    fn invalid_and_unsupported_images_are_rejected() {
        for invalid in [
            "",
            "red",
            "none,",
            "linear-gradient()",
            "linear-gradient(red)",
            "linear-gradient(to right, red)",
            "linear-gradient(to left right, red, blue)",
            "linear-gradient(to middle, red, blue)",
            "linear-gradient(45, red, blue)",
            "linear-gradient(red, , blue)",
            "linear-gradient(red, blue,)",
            "linear-gradient(red, 30%, blue)",
            "linear-gradient(red 1% 2% 3%, blue)",
            "linear-gradient(red banana, blue)",
            "linear-gradient(red, blue), banana",
            "radial-gradient(circle 10px 20px, red, blue)",
            "radial-gradient(ellipse 10px, red, blue)",
            "radial-gradient(10%, red, blue)",
            "conic-gradient(from, red, blue)",
            "conic-gradient(red 10px, blue)",
            "cross-fade(url(a.png), url(b.png), 50%)",
            "image-set(\"a.png\" 1x)",
        ] {
            assert_eq!(parse(invalid), None, "{invalid}");
        }
    }

    fn first(value: &str) -> BackgroundImage {
        parse(value).unwrap().remove(0)
    }

    #[test]
    fn radial_gradients_resolve_shape_size_and_position() {
        let radial = |text: &str| match first(&format!("radial-gradient({text})")) {
            BackgroundImage::RadialGradient(gradient) => gradient,
            other => panic!("{other:?}"),
        };
        // Default: farthest-corner ellipse in the middle of a 100 by 50 box.
        let ((cx, cy), (rx, ry)) = radial("red, blue").geometry(100.0, 50.0);
        assert_close(&[cx, cy], &[50.0, 25.0]);
        assert_close(&[rx, ry], &[50.0 * 2f32.sqrt(), 25.0 * 2f32.sqrt()]);
        let geometry = |text: &str| radial(text).geometry(100.0, 50.0);
        assert_eq!(geometry("circle closest-side, red, blue").1, (25.0, 25.0));
        assert_eq!(geometry("circle farthest-side, red, blue").1, (50.0, 50.0));
        assert_eq!(geometry("ellipse closest-side, red, blue").1, (50.0, 25.0));
        let corner = 50f32.hypot(25.0);
        assert_close(&[geometry("circle, red, blue").1.0], &[corner]);
        // Explicit sizes and positions.
        assert_eq!(geometry("circle 10px, red, blue").1, (10.0, 10.0));
        assert_eq!(geometry("20px 10px, red, blue").1, (20.0, 10.0));
        assert_eq!(geometry("50% 20%, red, blue").1, (50.0, 10.0));
        let ((cx, cy), (rx, _)) = geometry("closest-side at 10px 40px, red, blue");
        assert_close(&[cx, cy, rx], &[10.0, 40.0, 10.0]);
        assert!(!radial("red, blue").repeating);
        assert!(matches!(
            first("repeating-radial-gradient(red 10px, blue 20px)"),
            BackgroundImage::RadialGradient(RadialGradient {
                repeating: true,
                ..
            })
        ));
    }

    #[test]
    fn conic_gradients_take_angles_and_percentages() {
        let BackgroundImage::ConicGradient(gradient) =
            first("conic-gradient(from 90deg at 25% 75%, red 0deg, blue 0.5turn, lime 75%)")
        else {
            panic!("not conic");
        };
        assert_eq!(gradient.from_degrees, 90.0);
        assert_close(&gradient.offsets(), &[0.0, 0.5, 0.75]);
        assert_close(
            &[
                gradient.center(100.0, 40.0).0,
                gradient.center(100.0, 40.0).1,
            ],
            &[25.0, 30.0],
        );
        assert!(matches!(
            first("repeating-conic-gradient(red, blue 10%)"),
            BackgroundImage::ConicGradient(ConicGradient {
                repeating: true,
                ..
            })
        ));
    }

    #[test]
    fn image_sets_choose_a_candidate_and_scale_by_density() {
        let BackgroundImage::Url(image) = first("image-set(url(a.png) 1x, url(b.png) 2x)") else {
            panic!("not a url");
        };
        assert_eq!(image.key, ImageKey::Src("a.png".into()));
        assert_eq!(image.density, 1.0);
        let BackgroundImage::Url(image) = first("image-set(url(b.png) 2x, url(c.png) 3x)") else {
            panic!("not a url");
        };
        assert_eq!(image.key, ImageKey::Src("c.png".into()));
        assert_eq!(image.density, 3.0);
        assert!(matches!(
            first("image-set(linear-gradient(red, blue) 1x)"),
            BackgroundImage::LinearGradient(_)
        ));
    }

    #[test]
    fn missing_and_decreasing_positions_are_fixed_up() {
        let check = |text: &str, expected: &[f32]| {
            assert_close(&gradient(text).offsets(200.0), expected);
        };
        check("red, blue, lime", &[0.0, 0.5, 1.0]);
        check("red, blue, lime, aqua 60%, red", &[0.0, 0.2, 0.4, 0.6, 1.0]);
        check("red 50px, blue 10%, lime", &[0.25, 0.25, 1.0]);
        check("red -50%, blue 150%", &[-0.5, 1.5]);
    }

    #[test]
    fn gradient_lines_reach_the_corners() {
        let line = |text: &str, width, height| {
            let ((ax, ay), (bx, by)) = gradient(text).line(width, height);
            [ax, ay, bx, by]
        };
        assert_close(&line("red, blue", 100.0, 40.0), &[50.0, 0.0, 50.0, 40.0]);
        assert_close(
            &line("to left, red, blue", 100.0, 40.0),
            &[100.0, 20.0, 0.0, 20.0],
        );
        assert_close(
            &line("45deg, red, blue", 100.0, 100.0),
            &[0.0, 100.0, 100.0, 0.0],
        );
        // The middle of a corner gradient joins the other two corners.
        let [ax, ay, bx, by] = line("to bottom right, red, blue", 100.0, 40.0);
        let along = |x: f32, y: f32| {
            let (dx, dy) = (bx - ax, by - ay);
            ((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)
        };
        assert_close(
            &[
                along(0.0, 0.0),
                along(100.0, 0.0),
                along(0.0, 40.0),
                along(100.0, 40.0),
            ],
            &[0.0, 0.5, 0.5, 1.0],
        );
    }
}
