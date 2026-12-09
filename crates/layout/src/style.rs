//! Typed computed values for the properties layout consumes.
//!
//! [`css::style_document`] produces cascaded, inherited declarations as text.
//! This module parses `display`, box dimensions and edges, `box-sizing`, text
//! colors, `text-align`, `line-height`, `border-*-radius`, `box-shadow`,
//! `position`, `float`, the inset properties (`top`, `right`, `bottom`,
//! `left`), and the flex subset (`flex-direction`, `flex-grow`, `flex-shrink`,
//! `flex-basis`, `flex-wrap`, `align-content`, `order`, and `gap`), and the
//! grid properties ([`crate::grid::GridStyle`]). Other properties use their initial values. A
//! missing or unparsable value falls back to the initial value. Lengths are
//! resolved to CSS pixels here; percentages are kept because they resolve
//! against the containing block during layout.

use std::rc::Rc;
use std::sync::Arc;

use css::values::{LengthContext, parse_length, parse_percentage};
use css::{CssColor, Declaration};

use crate::background::{build_layers, parse_background_image};
use crate::shadow::parse_box_shadow;
use crate::{
    BackgroundLayer, BorderRadius, BoxShadow, CornerRadius, Corners, LengthPercentage, Sides,
};

/// The outer display type: how a box participates in its parent's formatting
/// context (CSS Display 3 §2.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DisplayOutside {
    Block,
    Inline,
}

/// The inner display type: the formatting context a box establishes for its
/// children (CSS Display 3 §2.2).
///
/// Inner formatting context established by a generated box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DisplayInside {
    Flow,
    FlowRoot,
    Flex,
    Grid,
    Table,
}

/// The computed `display` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Display {
    /// The element and its descendants generate no boxes.
    None,
    /// The element generates no box; its children are boxed as if they were
    /// children of its parent.
    Contents,
    /// The element generates a principal box.
    Box {
        outside: DisplayOutside,
        inside: DisplayInside,
    },
}

/// Whether `value` is a valid CSS-wide or color keyword that
/// [`css::parse_color`] maps to "no color", so it is not worth logging.
fn is_no_color_keyword(value: &str) -> bool {
    ["transparent", "inherit", "initial", "unset", "currentcolor"]
        .iter()
        .any(|keyword| value.eq_ignore_ascii_case(keyword))
}

/// Whether `value` is a CSS-wide keyword, which resolves to the initial value
/// for non-inherited properties.
fn is_css_wide_keyword(value: &str) -> bool {
    ["inherit", "initial", "unset", "revert", "revert-layer"]
        .iter()
        .any(|keyword| value.eq_ignore_ascii_case(keyword))
}

/// Parses a `border-*-radius` longhand: one or two non-negative
/// `<length-percentage>` values, horizontal then vertical. One value sets both.
fn parse_corner_radius(
    value: &str,
    context: &LengthContext,
) -> Option<CornerRadius<LengthPercentage>> {
    let component = |part: &str| {
        let parsed = match parse_percentage(part) {
            Some(percent) => LengthPercentage::Percent(percent),
            None => LengthPercentage::Px(parse_length(part)?.to_px(context)),
        };
        let (LengthPercentage::Px(amount) | LengthPercentage::Percent(amount)) = parsed;
        (amount.is_finite() && amount >= 0.0).then_some(parsed)
    };
    match *value.split_ascii_whitespace().collect::<Vec<_>>() {
        [both] => {
            let radius = component(both)?;
            Some(CornerRadius {
                horizontal: radius,
                vertical: radius,
            })
        }
        [horizontal, vertical] => Some(CornerRadius {
            horizontal: component(horizontal)?,
            vertical: component(vertical)?,
        }),
        _ => None,
    }
}

impl Display {
    /// `display: inline`: a non-replaced inline box.
    pub(crate) const INLINE: Self = Self::Box {
        outside: DisplayOutside::Inline,
        inside: DisplayInside::Flow,
    };

    /// Parses `display`, including the multi-keyword syntax.
    ///
    /// `list-item` is accepted as a block box; list markers are not generated
    /// yet. Internal table values generate block containers whose
    /// [`TableRole`] the table layout reads; ruby values are laid out as
    /// inlines.
    fn parse(value: &str) -> Option<Self> {
        let value = value.trim().to_ascii_lowercase();
        let block = |inside| Self::Box {
            outside: DisplayOutside::Block,
            inside,
        };
        let inline = |inside| Self::Box {
            outside: DisplayOutside::Inline,
            inside,
        };
        let single = match value.as_str() {
            "none" => Some(Self::None),
            "contents" => Some(Self::Contents),
            "block" | "list-item" => Some(block(DisplayInside::Flow)),
            "inline"
            | "ruby"
            | "ruby-base"
            | "ruby-text"
            | "ruby-base-container"
            | "ruby-text-container" => Some(inline(DisplayInside::Flow)),
            "inline-block" => Some(inline(DisplayInside::FlowRoot)),
            "inline-grid" => Some(inline(DisplayInside::Grid)),
            "inline-table" => Some(inline(DisplayInside::Table)),
            "inline-flex" => Some(inline(DisplayInside::Flex)),
            "flex" => Some(block(DisplayInside::Flex)),
            "grid" => Some(block(DisplayInside::Grid)),
            "table" => Some(block(DisplayInside::Table)),
            "flow-root" | "table-row-group" | "table-header-group" | "table-footer-group"
            | "table-row" | "table-cell" | "table-column-group" | "table-column"
            | "table-caption" => Some(block(DisplayInside::FlowRoot)),
            _ => None,
        };
        if single.is_some() {
            return single;
        }
        let mut outside = None;
        let mut inside = None;
        for keyword in value.split_ascii_whitespace() {
            match keyword {
                "block" if outside.is_none() => outside = Some(DisplayOutside::Block),
                "inline" if outside.is_none() => outside = Some(DisplayOutside::Inline),
                "flow" if inside.is_none() => inside = Some(DisplayInside::Flow),
                "flow-root" if inside.is_none() => inside = Some(DisplayInside::FlowRoot),
                "flex" if inside.is_none() => inside = Some(DisplayInside::Flex),
                "grid" if inside.is_none() => inside = Some(DisplayInside::Grid),
                "table" if inside.is_none() => inside = Some(DisplayInside::Table),
                "list-item" => {}
                _ => return None,
            }
        }
        Some(Self::Box {
            outside: outside.unwrap_or(DisplayOutside::Block),
            inside: inside.unwrap_or(DisplayInside::Flow),
        })
    }

    /// Blockifies the display type (CSS Display 3 §2.7), as required for the
    /// root element.
    pub(crate) fn blockified(self) -> Self {
        match self {
            Self::None => Self::None,
            Self::Contents => Self::Box {
                outside: DisplayOutside::Block,
                inside: DisplayInside::Flow,
            },
            Self::Box { inside, .. } => Self::Box {
                outside: DisplayOutside::Block,
                inside,
            },
        }
    }
}

/// The role a box plays inside a table (CSS 2.2 §17.2), from the internal
/// table `display` values. Boxes outside tables have [`TableRole::None`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum TableRole {
    /// Not a table-internal box.
    #[default]
    None,
    /// `table-row-group`.
    RowGroup,
    /// `table-header-group`: laid out before the other row groups.
    HeaderGroup,
    /// `table-footer-group`: laid out after the other row groups.
    FooterGroup,
    /// `table-row`.
    Row,
    /// `table-cell`.
    Cell,
    /// `table-caption`.
    Caption,
    /// `table-column`; generates no box of its own.
    Column,
    /// `table-column-group`; generates no box of its own.
    ColumnGroup,
}

impl TableRole {
    /// The role an internal table `display` value gives a box.
    fn parse(display: &str) -> Self {
        match display.trim().to_ascii_lowercase().as_str() {
            "table-row-group" => Self::RowGroup,
            "table-header-group" => Self::HeaderGroup,
            "table-footer-group" => Self::FooterGroup,
            "table-row" => Self::Row,
            "table-cell" => Self::Cell,
            "table-caption" => Self::Caption,
            "table-column" => Self::Column,
            "table-column-group" => Self::ColumnGroup,
            _ => Self::None,
        }
    }

    /// Whether the role is one of the three row group roles.
    pub(crate) fn is_row_group(self) -> bool {
        matches!(self, Self::RowGroup | Self::HeaderGroup | Self::FooterGroup)
    }
}

/// How a block container places block-level children narrower than itself,
/// from the legacy `-webkit-left`, `-webkit-center`, and `-webkit-right`
/// values of `text-align`. The HTML rendering rules use them for `<center>`
/// and the `align` attribute, which align block-level descendants as well as
/// text (HTML §15.3.3). With [`BlockAlign::Auto`], margins alone decide
/// (CSS 2.2 §10.3.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum BlockAlign {
    /// Ordinary placement by margins.
    #[default]
    Auto,
    /// Against the left edge.
    Left,
    /// Centered in the leftover space.
    Center,
    /// Against the right edge.
    Right,
}

impl BlockAlign {
    /// The block alignment a computed `text-align` value implies.
    fn parse(text_align: Option<&str>) -> Self {
        match text_align.map(str::to_ascii_lowercase).as_deref() {
            Some("-webkit-left" | "-moz-left") => Self::Left,
            Some("-webkit-center" | "-moz-center") => Self::Center,
            Some("-webkit-right" | "-moz-right") => Self::Right,
            _ => Self::Auto,
        }
    }
}

/// The keyword of a computed `vertical-align` (CSS 2.2 §10.8.1). Table cells
/// use it to place their content (§17.5.3), treating `text-top` and
/// `text-bottom` as `baseline`; atomic inline-level boxes use it to sit in
/// their line. Baseline shifts (`sub`, `super`, lengths, percentages) are
/// [`VerticalAlign::Baseline`] plus
/// [`ComputedStyle::vertical_align_offset`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum VerticalAlign {
    /// `baseline`, and the baseline shifts.
    #[default]
    Baseline,
    /// `top`: aligned with the top of the line box.
    Top,
    /// `middle`: centered on the baseline plus half the x-height.
    Middle,
    /// `bottom`: aligned with the bottom of the line box.
    Bottom,
    /// `text-top`: aligned with the top of the parent's content area.
    TextTop,
    /// `text-bottom`: aligned with the bottom of the parent's content area.
    TextBottom,
}

/// The computed `position` value (CSS Positioned Layout 3 §2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Position {
    /// Normal flow; the inset properties do not apply.
    #[default]
    Static,
    /// Laid out in flow, then shifted by its insets.
    Relative,
    /// Out of flow, placed against the nearest positioned ancestor.
    Absolute,
    /// Out of flow, placed against the viewport.
    Fixed,
    /// Laid out in flow. Scroll-dependent sticking is not implemented, so it
    /// behaves as `relative` with zero offsets.
    Sticky,
}

impl Position {
    fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "static" => Some(Self::Static),
            "relative" => Some(Self::Relative),
            "absolute" => Some(Self::Absolute),
            "fixed" => Some(Self::Fixed),
            "sticky" | "-webkit-sticky" => Some(Self::Sticky),
            _ => None,
        }
    }
}

/// The computed `float` value (CSS 2.2 §9.5.1). Text is always
/// left-to-right, so `inline-start` is `left` and `inline-end` is `right`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Float {
    #[default]
    None,
    Left,
    Right,
}

impl Float {
    fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "left" | "inline-start" => Some(Self::Left),
            "right" | "inline-end" => Some(Self::Right),
            _ => None,
        }
    }
}

/// The computed `clear` value (CSS 2.2 §9.5.2): which earlier floats in
/// the same block formatting context a block-level box or float must be
/// placed below. As with [`Float`], text is left-to-right, so
/// `inline-start` is `left` and `inline-end` is `right`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Clear {
    #[default]
    None,
    Left,
    Right,
    Both,
}

impl Clear {
    fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "left" | "inline-start" => Some(Self::Left),
            "right" | "inline-end" => Some(Self::Right),
            "both" => Some(Self::Both),
            _ => None,
        }
    }

    /// Whether this value clears floats on the left (`left`) or right side.
    pub(crate) fn clears(self, left: bool) -> bool {
        match self {
            Self::None => false,
            Self::Left => left,
            Self::Right => !left,
            Self::Both => true,
        }
    }
}

/// A sizing value with lengths resolved to CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Dimension {
    Auto,
    Px(f32),
    Percent(f32),
    /// A `calc()` length-percentage: `px` plus `percent` of the basis.
    Calc {
        px: f32,
        percent: f32,
    },
    /// A `min()`/`max()`/`clamp()` (or `calc()` containing one) that depends
    /// on a percentage basis. The tree is interned (see `intern_calc`) so
    /// `Dimension` stays `Copy`.
    Expr(&'static css::values::CalcExpr),
    MinContent,
    MaxContent,
    FitContent,
}

/// Returns a process-lifetime copy of `expr`, reusing an earlier identical
/// one. Interning keeps [`Dimension`] `Copy` while bounding the memory used to
/// the number of distinct `min()`/`max()`/`clamp()` expressions seen, not the
/// number of restyles.
pub(crate) fn intern_calc(expr: css::values::CalcExpr) -> &'static css::values::CalcExpr {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static INTERNED: OnceLock<Mutex<HashMap<String, &'static css::values::CalcExpr>>> =
        OnceLock::new();
    let mut map = INTERNED
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // `Debug` output of the f32 tree is exact, so equal keys mean equal trees.
    map.entry(format!("{expr:?}"))
        .or_insert_with(|| Box::leak(Box::new(expr)))
}

impl Dimension {
    /// Resolves against `basis`, returning `None` for `auto` or for a
    /// percentage whose basis is indefinite.
    pub(crate) fn resolve(self, basis: Option<f32>) -> Option<f32> {
        match self {
            Self::Auto => None,
            Self::Px(px) => Some(px),
            Self::Percent(percent) => basis.map(|basis| basis * percent / 100.0),
            Self::Calc { px, percent } => basis.map(|basis| px + basis * percent / 100.0),
            Self::Expr(expr) => basis.map(|basis| expr.resolve(basis)),
            Self::MinContent | Self::MaxContent | Self::FitContent => None,
        }
    }

    /// Resolves treating `auto` and indefinite percentages as zero.
    pub(crate) fn resolve_or_zero(self, basis: Option<f32>) -> f32 {
        self.resolve(basis).unwrap_or(0.0)
    }
}

/// The `text-transform` property: how an element's text is cased before
/// it is measured and painted.
///
/// Only the case keywords are supported; `full-width` and
/// `full-size-kana` are ignored and treated as `none`. `capitalize`
/// works per text node, so a word split across elements (`a<b>b</b>`)
/// gets a capital at the start of each piece.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum TextTransform {
    /// Text is left as written.
    #[default]
    None,
    /// Every character is upper-cased.
    Uppercase,
    /// Every character is lower-cased.
    Lowercase,
    /// The first letter of each word is upper-cased.
    Capitalize,
}

/// Parses the common one- and two-component forms of `object-position`.
/// Edge-offset three- and four-component forms are not implemented yet.
fn parse_object_position(
    value: &str,
    context: &LengthContext,
) -> Option<(LengthPercentage, LengthPercentage)> {
    let parse_component = |part: &str| {
        if let Some(percent) = parse_percentage(part) {
            Some(LengthPercentage::Percent(percent))
        } else {
            Some(LengthPercentage::Px(parse_length(part)?.to_px(context)))
        }
    };
    let parse_x = |part: &str| match part.to_ascii_lowercase().as_str() {
        "left" => Some(LengthPercentage::Percent(0.0)),
        "center" => Some(LengthPercentage::Percent(50.0)),
        "right" => Some(LengthPercentage::Percent(100.0)),
        "top" | "bottom" => None,
        _ => parse_component(part),
    };
    let parse_y = |part: &str| match part.to_ascii_lowercase().as_str() {
        "top" => Some(LengthPercentage::Percent(0.0)),
        "center" => Some(LengthPercentage::Percent(50.0)),
        "bottom" => Some(LengthPercentage::Percent(100.0)),
        "left" | "right" => None,
        _ => parse_component(part),
    };
    let parts: Vec<_> = value.split_ascii_whitespace().collect();
    match parts.as_slice() {
        [one] if matches!(one.to_ascii_lowercase().as_str(), "top" | "bottom") => {
            Some((LengthPercentage::Percent(50.0), parse_y(one)?))
        }
        [one] => Some((parse_x(one)?, LengthPercentage::Percent(50.0))),
        [first, second] if matches!(first.to_ascii_lowercase().as_str(), "top" | "bottom") => {
            Some((parse_x(second)?, parse_y(first)?))
        }
        [first, second]
            if first.eq_ignore_ascii_case("center")
                && matches!(second.to_ascii_lowercase().as_str(), "left" | "right") =>
        {
            Some((parse_x(second)?, parse_y(first)?))
        }
        [first, second] => Some((parse_x(first)?, parse_y(second)?)),
        _ => None,
    }
}

/// The `object-fit` property: how a replaced element's picture is fitted into
/// its content box (CSS Images 3 §5.5).
///
/// `object-position` controls the picture's alignment after fitting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum ObjectFit {
    /// Stretch the picture to the content box, ignoring its aspect ratio.
    #[default]
    Fill,
    /// Scale the picture to fit inside the content box, keeping its ratio.
    Contain,
    /// Scale the picture to cover the content box, keeping its ratio; the
    /// overflow is clipped. Typical for background videos.
    Cover,
    /// Draw the picture at its natural size, clipped to the content box.
    None,
    /// The smaller of [`ObjectFit::None`] and [`ObjectFit::Contain`].
    ScaleDown,
}

impl ObjectFit {
    /// Parses an `object-fit` keyword, or `None` when unsupported.
    pub(crate) fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "fill" => Self::Fill,
            "contain" => Self::Contain,
            "cover" => Self::Cover,
            "none" => Self::None,
            "scale-down" => Self::ScaleDown,
            _ => return None,
        })
    }

    /// The rectangle, relative to the content box's top-left corner, that a
    /// picture of `natural` (width, height) occupies inside a `width` x
    /// `height` content box. It may extend past the content box; callers clip.
    pub fn destination(self, natural: (f32, f32), width: f32, height: f32) -> (f32, f32, f32, f32) {
        self.destination_at_position(
            natural,
            width,
            height,
            (
                LengthPercentage::Percent(50.0),
                LengthPercentage::Percent(50.0),
            ),
        )
    }

    /// The picture rectangle for a CSS object position. Each percentage is
    /// relative to the free space between the content box and fitted picture;
    /// lengths offset from the corresponding content-box edge.
    pub fn destination_at_position(
        self,
        natural: (f32, f32),
        width: f32,
        height: f32,
        position: (LengthPercentage, LengthPercentage),
    ) -> (f32, f32, f32, f32) {
        let (nw, nh) = natural;
        if nw <= 0.0 || nh <= 0.0 {
            return (0.0, 0.0, width, height);
        }
        let (w, h) = match self {
            Self::Fill => (width, height),
            Self::None => (nw, nh),
            Self::Contain => {
                let scale = (width / nw).min(height / nh);
                (nw * scale, nh * scale)
            }
            Self::Cover => {
                let scale = (width / nw).max(height / nh);
                (nw * scale, nh * scale)
            }
            Self::ScaleDown => {
                let scale = (width / nw).min(height / nh).min(1.0);
                (nw * scale, nh * scale)
            }
        };
        (
            position.0.resolve(width - w),
            position.1.resolve(height - h),
            w,
            h,
        )
    }
}

/// Computed `line-height`; unitless values remain multipliers so descendants
/// apply them to their own font size, while lengths and percentages inherit as lengths.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum LineHeight {
    Normal,
    Number(f32),
    Length(f32),
}

impl LineHeight {
    fn parse(value: &str, context: &LengthContext, font_size: f32) -> Option<Self> {
        let value = value.trim().to_ascii_lowercase();
        if value == "normal" {
            return Some(Self::Normal);
        }
        if let Ok(number) = value.parse::<f32>() {
            return (number.is_finite() && number >= 0.0).then_some(Self::Number(number));
        }
        if let Some(percent) = parse_percentage(&value) {
            let px = font_size * percent / 100.0;
            return (px.is_finite() && px >= 0.0).then_some(Self::Length(px));
        }
        let px = parse_length(&value)?.to_px(context);
        (px.is_finite() && px >= 0.0).then_some(Self::Length(px))
    }

    pub(crate) fn used(self, font_size: f32, normal: f32) -> f32 {
        match self {
            Self::Normal => normal,
            Self::Number(n) => font_size * n,
            Self::Length(px) => px,
        }
    }
}

impl TextTransform {
    /// Parses a `text-transform` value, returning `None` for unsupported
    /// or invalid values.
    fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "uppercase" => Some(Self::Uppercase),
            "lowercase" => Some(Self::Lowercase),
            "capitalize" => Some(Self::Capitalize),
            _ => None,
        }
    }

    /// Returns `text` with this transform applied.
    pub(crate) fn apply(self, text: &str) -> String {
        match self {
            Self::None => text.to_owned(),
            Self::Uppercase => text.to_uppercase(),
            Self::Lowercase => text.to_lowercase(),
            Self::Capitalize => {
                let mut out = String::with_capacity(text.len());
                let mut at_word_start = true;
                for character in text.chars() {
                    if at_word_start && character.is_alphanumeric() {
                        out.extend(character.to_uppercase());
                    } else {
                        out.push(character);
                    }
                    at_word_start = character.is_whitespace();
                }
                out
            }
        }
    }
}

/// The `text-align` property: how inline content is placed within each line
/// box (CSS Text 3 §7.1).
///
/// Text is always left-to-right today, so `start` behaves as `left` and `end`
/// as `right`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum TextAlign {
    /// Aligned to the start edge of the line box.
    #[default]
    Start,
    /// Aligned to the end edge of the line box.
    End,
    /// Aligned to the left edge.
    Left,
    /// Aligned to the right edge.
    Right,
    /// Centered in the line box.
    Center,
    /// Stretched to both edges by widening spaces, except on the last line
    /// and lines ending in a forced break, which are start-aligned.
    Justify,
    /// Like `start` or `end`, but resolved against the parent's direction;
    /// replaced with the parent's value when styles are resolved.
    MatchParent,
}

impl TextAlign {
    /// Parses a `text-align` value, returning `None` for invalid values.
    /// The legacy `-webkit-` keywords map to their plain equivalents.
    fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "start" | "initial" | "unset" => Some(Self::Start),
            "end" => Some(Self::End),
            "left" | "-webkit-left" => Some(Self::Left),
            "right" | "-webkit-right" => Some(Self::Right),
            "center" | "-webkit-center" => Some(Self::Center),
            "justify" => Some(Self::Justify),
            "match-parent" | "inherit" => Some(Self::MatchParent),
            _ => None,
        }
    }

    /// The text-align computed for an element whose cascaded value is
    /// `value`, falling back to `parent` for `match-parent` and to `start`
    /// for invalid values.
    pub(crate) fn compute(value: Option<&str>, parent: impl FnOnce() -> Self) -> Self {
        match value.map(|value| (value, Self::parse(value.trim()))) {
            None => Self::Start,
            Some((_, Some(Self::MatchParent))) => parent(),
            Some((_, Some(align))) => align,
            Some((value, None)) => {
                log::debug!("ignoring invalid text-align value {value:?}; using start");
                Self::Start
            }
        }
    }

    /// The fraction of a line's free space placed before its content in a
    /// left-to-right line: 0 for left, 0.5 for center, 1 for right.
    pub(crate) fn offset_fraction(self) -> f32 {
        match self {
            Self::Start | Self::Left | Self::Justify | Self::MatchParent => 0.0,
            Self::Center => 0.5,
            Self::End | Self::Right => 1.0,
        }
    }
}

/// The computed `box-sizing`: which box `width`, `height`, and their `min-*`
/// and `max-*` limits size (CSS Box Sizing 3 §4.1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum BoxSizing {
    /// The sizes are the content box's.
    #[default]
    ContentBox,
    /// The sizes are the border box's, so padding and borders is subtracted to get the content size.
    BorderBox,
}

impl BoxSizing {
    /// Parses a `box-sizing` value, ignoring ASCII case.
    fn parse(value: &str) -> Option<Self> {
        if value.eq_ignore_ascii_case("content-box") {
            Some(Self::ContentBox)
        } else if value.eq_ignore_ascii_case("border-box") {
            Some(Self::BorderBox)
        } else {
            None
        }
    }
}

/// The values layout reads from one element's computed style.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ComputedStyle {
    pub display: Display,
    /// Whether the original display value included `list-item`.
    pub list_item: bool,
    /// Marker glyph style used by list items.
    pub list_style_type: String,
    pub hidden: bool,
    /// End ellipsis for overflowing LTR text runs; atomic content and bidi placement are unsupported.
    pub ellipsis: bool,
    /// `-webkit-line-clamp` (or `line-clamp`): the most lines of the box's
    /// own inline content to show, the last ending in an ellipsis. `None`
    /// when unset or `none`. Anonymous boxes inherit it from their parent,
    /// so a clamped `display: -webkit-box` container clamps the anonymous
    /// flex item holding its text; a clamped vertical `-webkit-box` is laid
    /// out as a block container, as in Chrome. Lines in nested block
    /// children are not counted.
    pub line_clamp: Option<usize>,
    /// Whether `contain` includes size containment (`size`, `strict`, or
    /// `inline-size`): the box is sized as if it had no contents.
    /// `inline-size` is treated like `size` for both axes.
    pub contain_size: bool,
    /// Whether `contain` includes layout containment (`layout`, `content`,
    /// or `strict`): the box is an independent formatting context and the
    /// containing block of absolutely positioned descendants.
    pub contain_layout: bool,
    /// Whether `contain` includes paint containment (`paint`, `content`, or
    /// `strict`): descendants are clipped to the padding box.
    pub contain_paint: bool,
    /// Whether text runs are clipped (and ellipsized) at the content edge:
    /// the used `overflow-x` is not `visible`.
    pub clip_overflow: bool,
    /// Whether the used `overflow-x` clips descendants at the padding box.
    /// `hidden`, `clip`, `scroll`, and `auto` all clip; scrolling inside a
    /// box is not supported, so `scroll` and `auto` behave like `hidden`.
    pub clip_x: bool,
    /// Whether the used `overflow-y` clips descendants at the padding box.
    pub clip_y: bool,
    /// Whether the box is a scroll container: `overflow` is `hidden`,
    /// `scroll`, or `auto` on either axis (`clip` alone is not). A flex
    /// item that is one has no content-based automatic minimum size.
    pub scroll_container: bool,
    /// Whether `-webkit-overflow-scrolling: touch` requests its legacy
    /// stacking context behavior. Momentum scrolling itself requires touch
    /// input and a scroll container, neither of which layout models yet.
    pub webkit_overflow_scrolling_touch: bool,
    /// The computed `opacity`, from 0 (invisible) to 1 (opaque). Inline
    /// boxes fold it into their colors instead; see [`StyleMap`].
    ///
    /// [`StyleMap`]: crate::box_tree::StyleMap
    pub opacity: f32,
    /// The computed `filter` functions in application order; empty for
    /// `none`. `url()` references are unsupported and invalidate the value.
    pub filter: Arc<[crate::FilterFunction]>,
    /// Blur radius for the supported `backdrop-filter: blur(<px>)` subset.
    /// Zero represents `none`; other filter functions and units are ignored.
    pub backdrop_blur: f32,
    /// The computed `clip`, `clip-path`, and `mask-*` properties; `None`
    /// when none applies.
    pub effects: Option<Arc<crate::LayerEffects>>,
    /// The computed `z-index`; `None` for `auto`.
    pub z_index: Option<i32>,
    /// Whether the element is a flex item, for which `z-index` applies
    /// without positioning. Set by the style map, which knows the parent.
    pub flex_item: bool,
    /// Whether the element is a grid item, which paints atomically like an
    /// inline-block (CSS Grid 1 §9.1). Set by the style map.
    pub grid_item: bool,
    /// The computed `transform` and `transform-origin`; `None` for `none`.
    pub transform: Option<crate::Transform>,
    pub nowrap: bool,
    /// Normal, break-all, keep-all, or the legacy break-word mode.
    pub word_break: String,
    /// `overflow-wrap` (and its legacy alias `word-wrap`), inherited: `normal`,
    /// `break-word`, or `anywhere`. `break-word` and `anywhere` break an
    /// otherwise unbreakable word that overflows its line; only `anywhere`
    /// also lowers min-content sizes.
    pub overflow_wrap: String,
    pub cursor: String,
    pub user_select: String,
    /// Rendering hint: optimizeSpeed snaps glyph origins; other modes retain precision.
    pub text_rendering: String,
    pub margin: Sides<Dimension>,
    pub padding: Sides<Dimension>,
    /// `width`, measuring the box chosen by `box_sizing`; read the content
    /// width through [`ComputedStyle::content_width`]. Non-replaced boxes
    /// support the `min-content`, `max-content`, and `fit-content` keywords.
    pub width: Dimension,
    /// `height`, as for `width`; see [`ComputedStyle::content_height`].
    pub height: Dimension,
    /// Preferred width-to-height ratio from `aspect-ratio`; `None` means `auto`.
    pub aspect_ratio: Option<f32>,
    /// Which box `width`, `height`, and their limits measure.
    pub box_sizing: BoxSizing,
    /// `min-width`; ordinary blocks, replaced elements, and flex items honor it.
    pub min_width: Dimension,
    /// `min-height`; blocks, replaced elements, and flex items honor it.
    pub min_height: Dimension,
    /// Whether `min-width` was left at the flex item's automatic minimum.
    pub min_width_auto: bool,
    /// Whether `min-height` was left at the flex item's automatic minimum.
    pub min_height_auto: bool,
    /// `max-width`, with `none` stored as [`Dimension::Auto`]. Blocks in
    /// normal flow, inline-blocks, floats, and replaced elements honor it;
    /// flex items do not yet. Like `min-width`, it accepts the
    /// `min-content`, `max-content`, and `fit-content` keywords on
    /// non-replaced boxes.
    pub max_width: Dimension,
    /// `max-height`, with `none` stored as Auto; blocks and replaced elements honor it.
    pub max_height: Dimension,
    pub font_size: f32,
    /// Computed `letter-spacing` in CSS pixels; zero represents `normal`.
    pub letter_spacing: f32,
    pub line_height: LineHeight,
    /// The computed `font-family` list, unquoted, in order of preference.
    /// Empty means the user agent's default font.
    pub font_families: Rc<[String]>,
    /// The computed `font-weight`, from 1 to 1000.
    pub font_weight: u16,
    /// Whether the computed `font-style` is italic or oblique.
    pub font_italic: bool,
    /// The face [`crate::FontMetrics::select_font`] chose for the three
    /// properties above. Set by the style map, which knows the fonts.
    pub font: crate::FontId,
    /// Whether `font` must be emboldened and slanted to match `font_weight`
    /// and `font_italic`, from [`crate::FontMetrics::font_synthesis`].
    pub font_synthesis: (bool, bool),
    pub color: CssColor,
    pub text_transform: TextTransform,
    /// The computed `object-fit` (not inherited).
    pub object_fit: ObjectFit,
    /// The computed `object-position`, horizontal then vertical. Percentages
    /// are retained until the fitted picture dimensions are known.
    pub object_position: (LengthPercentage, LengthPercentage),
    /// Lines painted over this element's text by `text-decoration`.
    pub text_decoration: Vec<String>,
    /// Whether underlines approximately skip descenders (`auto`) or remain
    /// continuous (`none`). The automatic behavior uses character advances,
    /// not glyph ink bounds.
    pub text_decoration_skip_ink: bool,
    /// The baseline shift of `vertical-align` in CSS pixels, positive
    /// downward: `sub`, `super`, lengths, and percentages of the line-height.
    /// Keyword alignment (`middle`, `top`, ...) is in `vertical_align`.
    pub vertical_align_offset: f32,
    pub text_align: TextAlign,
    /// How block-level children narrower than this box are placed, from the
    /// legacy `-webkit-*` `text-align` values; inherited with `text-align`.
    pub block_align: BlockAlign,
    /// The `vertical-align` keyword, which places a table cell's content.
    pub vertical_align: VerticalAlign,
    /// The box's role inside a table, from its `display` value.
    pub table_role: TableRole,
    /// The number of columns and rows a table cell spans, from the `colspan`
    /// and `rowspan` attributes of `td` and `th`; `(1, 1)` otherwise.
    pub table_span: (u32, u32),
    /// The computed `border-spacing`, horizontal then vertical, in CSS
    /// pixels. Used by tables with separated borders.
    pub border_spacing: (f32, f32),
    /// Whether `border-collapse` is `collapse`, which removes the spacing
    /// between cells. Borders are not merged.
    pub border_collapse: bool,
    /// Whether `caption-side` is `bottom`.
    pub caption_bottom: bool,
    /// Whether a form control is drawn with the platform's native look: its
    /// `appearance` is not `none` and no author-origin declaration sets its
    /// border or background (HTML §15.5.1). Meaningless for other elements.
    pub native_appearance: bool,
    /// Whether `appearance` (or `-webkit-appearance`) is `none`: native
    /// widget decorations such as drop-down arrows and checkbox / radio
    /// glyphs are not painted, leaving a plain box styled by author CSS.
    pub appearance_none: bool,
    pub background_color: Option<CssColor>,
    /// The computed `background-image` list, first (topmost) layer first.
    pub background_layers: Arc<[BackgroundLayer]>,
    /// The bottom layer's `background-clip`, which bounds the background
    /// color.
    pub background_color_clip: crate::BackgroundBox,
    pub borders: crate::BoxStyle,
    /// Outline color; `currentcolor` resolves to the computed text color.
    pub outline_color: CssColor,
    /// Outline width in CSS pixels; CSS's `medium` is represented as 3px.
    pub outline_width: f32,
    /// Outline offset in CSS pixels; negative values draw inside the border edge.
    pub outline_offset: f32,
    /// Outline line pattern; `none` suppresses painting.
    pub outline_style: String,
    pub border_radius: BorderRadius,
    /// The computed `box-shadow` list, first (topmost) shadow first.
    pub box_shadow: Arc<[BoxShadow]>,
    pub flex_column: bool,
    /// Whether flex items use the reversed main-axis direction.
    pub flex_main_reverse: bool,
    /// Whether the computed inline direction is right-to-left.
    pub direction_rtl: bool,
    /// Whether the writing mode is vertical.
    pub writing_mode_vertical: bool,
    /// Whether a vertical writing mode progresses from right to left.
    pub writing_mode_vertical_rl: bool,
    /// Cross-axis placement for flex items; support includes start, center,
    /// end, and first-line baseline alignment when the container has a
    /// definite cross size.
    pub flex_align_items: String,
    /// This flex item's `align-self`; `auto` defers to the container's
    /// `align-items`.
    pub flex_align_self: String,
    /// Main-axis distribution for flex items when free space remains.
    pub flex_justify_content: String,
    pub flex_grow: f32,
    /// Flex base size before free-space distribution; `auto` uses the
    /// corresponding main-size property or the item's intrinsic size.
    pub flex_basis: Dimension,
    /// The factor used to distribute negative free space among flex items.
    pub flex_shrink: f32,
    /// The gap between flex lines in a row container or between items in a
    /// column container, in CSS pixels (`row-gap`, or the first `gap` value).
    pub row_gap: f32,
    /// The gap between flex items in a row container or between lines in a
    /// column container, in CSS pixels (`column-gap`, or the last `gap` value).
    pub column_gap: f32,
    /// The grid container and grid item properties (templates, placement,
    /// gaps as percentages, and box alignment); see [`crate::grid`].
    pub grid: Rc<crate::grid::GridStyle>,
    /// Whether a flex container breaks items onto multiple lines
    /// (`flex-wrap: wrap` or `wrap-reverse`).
    pub flex_wrap: bool,
    /// Whether `flex-wrap: wrap-reverse` stacks lines from the cross end.
    pub flex_wrap_reverse: bool,
    /// Distribution of flex lines on the cross axis (`align-content`); one of
    /// `normal`, `stretch`, `flex-start`, `flex-end`, `center`,
    /// `space-between`, `space-around`, or `space-evenly`.
    pub flex_align_content: String,
    /// The `order` of a flex item, which sorts items before layout.
    pub order: i32,
    /// The text a `::before` / `::after` box holds, from the `content`
    /// property. `None` means no box is generated. Ignored on elements.
    pub content: Option<String>,
    pub position: Position,
    /// The computed `float`; always [`Float::None`] for absolutely
    /// positioned boxes (CSS 2.2 §9.7).
    pub float: Float,
    /// `clear`; honored by in-flow block-level boxes and floats.
    pub clear: Clear,
    /// The `top`, `right`, `bottom`, and `left` insets; `auto` by default.
    pub inset: Sides<Dimension>,
    /// Whether the specified `display` was inline-level before floating or
    /// absolute positioning blockified it. It decides an absolutely
    /// positioned box's static position inside a line.
    pub blockified_from_inline: bool,
}

impl ComputedStyle {
    /// Whether the box is taken out of flow by `position: absolute|fixed`.
    pub(crate) fn is_absolutely_positioned(&self) -> bool {
        matches!(self.position, Position::Absolute | Position::Fixed)
    }

    /// Whether the box is floated.
    pub(crate) fn is_floated(&self) -> bool {
        self.float != Float::None
    }

    /// Whether the box is floated or absolutely positioned.
    pub(crate) fn is_out_of_flow(&self) -> bool {
        self.is_floated() || self.is_absolutely_positioned()
    }

    /// Whether `position` is anything but `static`, which makes the box the
    /// containing block of absolutely positioned descendants.
    pub(crate) fn is_positioned(&self) -> bool {
        self.position != Position::Static
    }

    /// Whether the box is the containing block of absolutely positioned
    /// descendants: it is positioned, or contains layout or paint.
    pub(crate) fn contains_absolute(&self) -> bool {
        self.is_positioned() || self.contain_layout || self.contain_paint
    }
}

/// Parses a `contain` value into `(size, layout, paint)` containment.
/// `style` containment has no observable effect here and is ignored.
/// Returns `None` for an invalid value (treated as `none`).
fn parse_contain(value: &str) -> Option<(bool, bool, bool)> {
    let value = value.trim().to_ascii_lowercase();
    let value = value.trim_end_matches("!important").trim();
    let mut result = (false, false, false);
    for token in value.split_ascii_whitespace() {
        match token {
            "none" if value == "none" => {}
            "strict" => result = (true, true, true),
            "content" => (result.1, result.2) = (true, true),
            "size" | "inline-size" => result.0 = true,
            "layout" => result.1 = true,
            "paint" => result.2 = true,
            "style" => {}
            _ => return None,
        }
    }
    Some(result)
}

/// The used overflow clipping per axis for computed `overflow-x` and
/// `overflow-y` values (CSS Overflow 3 §3): `visible` beside a scrolling
/// value computes to `auto`, so if either axis is `hidden`, `scroll`, or
/// `auto`, both clip; otherwise only `clip` axes clip.
fn used_overflow(x: Option<&str>, y: Option<&str>) -> (bool, bool) {
    let classify = |value: Option<&str>| match value.map(str::to_ascii_lowercase).as_deref() {
        Some("hidden" | "scroll" | "auto" | "overlay") => 2,
        Some("clip") => 1,
        _ => 0,
    };
    let (x, y) = (classify(x), classify(y));
    if x == 2 || y == 2 {
        (true, true)
    } else {
        (x == 1, y == 1)
    }
}

/// Parses an `opacity` value: a number or percentage, clamped to 0..=1.
fn parse_opacity(value: &str) -> Option<f32> {
    let value = value.trim();
    let opacity = match css::values::parse_percentage(value) {
        Some(percent) => percent / 100.0,
        None => value.parse::<f32>().ok()?,
    };
    opacity.is_finite().then(|| opacity.clamp(0.0, 1.0))
}

/// Parses the supported `backdrop-filter` subset: `none` or `blur(<px>)`.
/// Returns `None` for unsupported functions, units, or malformed values.
fn parse_backdrop_blur(value: &str) -> Option<f32> {
    let value = value.trim();
    if value.eq_ignore_ascii_case("none") {
        return Some(0.0);
    }
    let open = value.find('(')?;
    if !value[..open].trim().eq_ignore_ascii_case("blur") {
        return None;
    }
    let inner = value[open + 1..].strip_suffix(')')?.trim();
    let unit_start = inner.len().checked_sub(2)?;
    let number = inner.get(..unit_start)?;
    let unit = inner.get(unit_start..)?;
    if !unit.eq_ignore_ascii_case("px") {
        return None;
    }
    let length = number.trim().parse::<f32>().ok()?;
    (length.is_finite() && length >= 0.0).then_some(length)
}

/// Parses a `content` value into the text a generated box holds.
///
/// Only quoted strings are supported; several strings are joined
/// (`"a" "b"` is `ab`). `none`, `normal`, and values with nothing
/// supported (`attr()`, counters, quotes, images) return `None`, so no box
/// is generated. Unsupported parts beside strings are skipped.
pub(crate) fn parse_content(value: &str) -> Option<String> {
    let value = value.trim();
    if value.eq_ignore_ascii_case("none") || value.eq_ignore_ascii_case("normal") {
        return None;
    }
    let mut text = String::new();
    let mut found = false;
    let mut chars = value.chars().peekable();
    while let Some(character) = chars.next() {
        if character != '"' && character != '\'' {
            continue;
        }
        let quote = character;
        found = true;
        while let Some(character) = chars.next() {
            match character {
                c if c == quote => break,
                '\\' => match chars.peek().copied() {
                    // An escaped newline continues the string.
                    Some('\n') => {
                        chars.next();
                    }
                    Some(hex) if hex.is_ascii_hexdigit() => {
                        let mut code = 0_u32;
                        for _ in 0..6 {
                            match chars.peek().and_then(|digit| digit.to_digit(16)) {
                                Some(digit) => {
                                    code = code * 16 + digit;
                                    chars.next();
                                }
                                None => break,
                            }
                        }
                        // One white space after a hex escape is part of it.
                        if chars.peek().is_some_and(|next| next.is_ascii_whitespace()) {
                            chars.next();
                        }
                        text.push(
                            char::from_u32(code)
                                .filter(|c| *c != '\0')
                                .unwrap_or('\u{FFFD}'),
                        );
                    }
                    Some(escaped) => {
                        text.push(escaped);
                        chars.next();
                    }
                    None => {}
                },
                c => text.push(c),
            }
        }
    }
    if !found {
        log::debug!("ignoring unsupported content value {value:?}");
    }
    found.then_some(text)
}

impl ComputedStyle {
    /// The style of a box with no element: initial values for every property,
    /// with inherited properties (`color`, `font-size`, `text-transform`, and
    /// `text-align`) taken from
    /// `parent` when given.
    ///
    /// Anonymous boxes use this (CSS 2.2 §9.2.1.1), as does the initial
    /// containing block with no parent.
    pub(crate) fn anonymous(parent: Option<&Self>) -> Self {
        let zero = Sides::from_array([Dimension::Px(0.0); 4]);
        Self {
            display: Display::Box {
                outside: DisplayOutside::Block,
                inside: DisplayInside::Flow,
            },
            list_item: false,
            list_style_type: parent.map_or_else(|| "disc".into(), |p| p.list_style_type.clone()),
            margin: zero,
            padding: zero,
            width: Dimension::Auto,
            height: Dimension::Auto,
            aspect_ratio: None,
            box_sizing: BoxSizing::ContentBox,
            hidden: false,
            ellipsis: false,
            line_clamp: parent.and_then(|p| p.line_clamp),
            contain_size: false,
            contain_layout: false,
            contain_paint: false,
            clip_overflow: false,
            clip_x: false,
            clip_y: false,
            scroll_container: false,
            webkit_overflow_scrolling_touch: false,
            opacity: 1.0,
            filter: Arc::from(Vec::new()),
            backdrop_blur: 0.0,
            effects: None,
            z_index: None,
            flex_item: false,
            grid_item: false,
            transform: None,
            nowrap: parent.is_some_and(|p| p.nowrap),
            word_break: parent.map_or_else(|| "normal".into(), |p| p.word_break.clone()),
            overflow_wrap: parent.map_or_else(|| "normal".into(), |p| p.overflow_wrap.clone()),
            cursor: parent.map_or_else(|| "auto".into(), |p| p.cursor.clone()),
            user_select: parent.map_or_else(|| "auto".into(), |p| p.user_select.clone()),
            text_rendering: parent.map_or_else(|| "auto".into(), |p| p.text_rendering.clone()),
            min_width: Dimension::Px(0.0),
            min_height: Dimension::Px(0.0),
            min_width_auto: true,
            min_height_auto: true,
            max_width: Dimension::Auto,
            max_height: Dimension::Auto,
            font_size: parent.map_or(css::values::MEDIUM_FONT_SIZE, |parent| parent.font_size),
            letter_spacing: parent.map_or(0.0, |parent| parent.letter_spacing),
            line_height: parent.map_or(LineHeight::Normal, |parent| parent.line_height),
            font_families: parent.map_or_else(
                || Rc::from(Vec::new()),
                |parent| Rc::clone(&parent.font_families),
            ),
            font_weight: parent.map_or(400, |parent| parent.font_weight),
            font_italic: parent.is_some_and(|parent| parent.font_italic),
            font: parent.map_or(crate::FontId::DEFAULT, |parent| parent.font),
            font_synthesis: parent.map_or((false, false), |parent| parent.font_synthesis),
            color: parent.map_or_else(
                || {
                    css::user_agent_default_color("color")
                        .expect("user-agent stylesheet must define html color")
                },
                |parent| parent.color,
            ),
            text_transform: parent.map_or(TextTransform::None, |parent| parent.text_transform),
            object_fit: ObjectFit::Fill,
            object_position: (
                LengthPercentage::Percent(50.0),
                LengthPercentage::Percent(50.0),
            ),
            text_decoration: parent.map_or_else(Vec::new, |parent| parent.text_decoration.clone()),
            text_decoration_skip_ink: parent.is_none_or(|parent| parent.text_decoration_skip_ink),
            vertical_align_offset: 0.0,
            text_align: parent.map_or(TextAlign::Start, |parent| parent.text_align),
            block_align: parent.map_or(BlockAlign::Auto, |parent| parent.block_align),
            vertical_align: VerticalAlign::Baseline,
            table_role: TableRole::None,
            table_span: (1, 1),
            border_spacing: parent.map_or((0.0, 0.0), |parent| parent.border_spacing),
            border_collapse: parent.is_some_and(|parent| parent.border_collapse),
            caption_bottom: parent.is_some_and(|parent| parent.caption_bottom),
            native_appearance: true,
            appearance_none: false,
            background_color: None,
            background_layers: Arc::from(Vec::new()),
            background_color_clip: crate::BackgroundBox::BorderBox,
            content: None,
            borders: crate::BoxStyle::default(),
            outline_color: css::user_agent_default_color("color")
                .expect("user-agent stylesheet must define html color"),
            outline_width: 3.0,
            outline_offset: 0.0,
            outline_style: "none".to_owned(),
            border_radius: BorderRadius::default(),
            box_shadow: Arc::from(Vec::new()),
            flex_column: false,
            flex_main_reverse: false,
            direction_rtl: false,
            writing_mode_vertical: false,
            writing_mode_vertical_rl: false,
            flex_align_items: "stretch".to_owned(),
            flex_align_self: "auto".to_owned(),
            flex_justify_content: "flex-start".to_owned(),
            flex_grow: 0.0,
            flex_basis: Dimension::Auto,
            flex_shrink: 1.0,
            row_gap: 0.0,
            column_gap: 0.0,
            grid: crate::grid::GridStyle::shared_default(),
            flex_wrap: false,
            flex_wrap_reverse: false,
            flex_align_content: "normal".to_owned(),
            order: 0,
            position: Position::Static,
            float: Float::None,
            clear: Clear::None,
            inset: Sides::from_array([Dimension::Auto; 4]),
            blockified_from_inline: false,
        }
    }

    /// Builds the style of an element from its computed declarations.
    ///
    /// `root_font_size` resolves `rem`; `viewport` resolves viewport units.
    /// `parent_text_align` supplies the parent's computed `text-align` for
    /// `match-parent`; it is only called when needed.
    pub(crate) fn from_declarations(
        declarations: &[Declaration],
        root_font_size: f32,
        viewport: crate::Size,
        parent_text_align: impl FnOnce() -> TextAlign,
    ) -> Self {
        let get = |property: &str| {
            declarations
                .iter()
                .find(|declaration| declaration.property == property)
                .map(|declaration| declaration.value.trim())
        };
        let mut style = Self::anonymous(None);
        if let Some(value) = get("list-style-type") {
            style.list_style_type = value.to_ascii_lowercase();
        } else if let Some(value) = get("list-style")
            && let Some(kind) = value.split_ascii_whitespace().find(|part| {
                matches!(
                    *part,
                    "disc"
                        | "circle"
                        | "square"
                        | "decimal"
                        | "decimal-leading-zero"
                        | "lower-alpha"
                        | "upper-alpha"
                        | "lower-latin"
                        | "upper-latin"
                        | "lower-roman"
                        | "upper-roman"
                        | "none"
                        | "disclosure-open"
                        | "disclosure-closed"
                )
            })
        {
            style.list_style_type = kind.to_ascii_lowercase();
        }
        style.content = get("content").and_then(parse_content);
        if let Some(value) = get("word-break")
            .filter(|v| ["normal", "break-all", "keep-all", "break-word"].contains(v))
        {
            style.word_break = value.to_owned();
        }
        if let Some(value) = get("overflow-wrap")
            .or_else(|| get("word-wrap"))
            .map(str::to_ascii_lowercase)
            .filter(|v| ["normal", "break-word", "anywhere"].contains(&v.as_str()))
        {
            style.overflow_wrap = value;
        }
        if let Some(value) = get("cursor") {
            // Image cursors use their required keyword fallback.
            style.cursor = value
                .rsplit(',')
                .next()
                .unwrap_or("auto")
                .trim()
                .to_ascii_lowercase();
        }
        if let Some(value) =
            get("user-select").filter(|v| ["auto", "none", "text", "all"].contains(v))
        {
            style.user_select = value.to_owned();
        }
        if let Some(value) = get("text-rendering").filter(|v| {
            [
                "auto",
                "optimizespeed",
                "optimizelegibility",
                "geometricprecision",
            ]
            .iter()
            .any(|k| v.eq_ignore_ascii_case(k))
        }) {
            style.text_rendering = value.to_ascii_lowercase();
        }

        style.list_item = get("display")
            .is_some_and(|v| v.split_ascii_whitespace().any(|part| part == "list-item"));
        style.display = match get("display") {
            Some(value) => Display::parse(value).unwrap_or_else(|| {
                log::debug!("ignoring invalid display value {value:?}; using inline");
                Display::INLINE
            }),
            None => Display::INLINE,
        };
        style.hidden = get("visibility").is_some_and(|v| {
            v.eq_ignore_ascii_case("hidden") || v.eq_ignore_ascii_case("collapse")
        });
        style.ellipsis = get("text-overflow").is_some_and(|v| v.eq_ignore_ascii_case("ellipsis"));
        style.line_clamp = get("-webkit-line-clamp")
            .or_else(|| get("line-clamp"))
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|lines| *lines > 0);
        // Chrome lays out a clamped `display: -webkit-box` with
        // `-webkit-box-orient: vertical` (computed here as a flex column) as
        // a block container, so its inline children share lines.
        if style.line_clamp.is_some()
            && get("flex-direction").is_some_and(|v| v.trim().eq_ignore_ascii_case("column"))
            && let Display::Box {
                outside,
                inside: DisplayInside::Flex,
            } = style.display
        {
            style.display = Display::Box {
                outside,
                inside: DisplayInside::FlowRoot,
            };
        }
        (style.clip_x, style.clip_y) = used_overflow(get("overflow-x"), get("overflow-y"));
        style.clip_overflow = style.clip_x;
        if let Some(value) = get("contain") {
            (
                style.contain_size,
                style.contain_layout,
                style.contain_paint,
            ) = parse_contain(value).unwrap_or_default();
            if style.contain_paint {
                // Paint containment clips at the padding box like
                // `overflow: clip`, whatever `overflow` says.
                (style.clip_x, style.clip_y, style.clip_overflow) = (true, true, true);
            }
        }
        style.scroll_container = [get("overflow-x"), get("overflow-y")].iter().any(|value| {
            value.is_some_and(|value| {
                ["hidden", "scroll", "auto", "overlay"]
                    .iter()
                    .any(|keyword| value.eq_ignore_ascii_case(keyword))
            })
        });
        style.webkit_overflow_scrolling_touch = get("-webkit-overflow-scrolling")
            .is_some_and(|value| value.eq_ignore_ascii_case("touch"));
        if let Some(value) = get("opacity") {
            match parse_opacity(value) {
                Some(opacity) => style.opacity = opacity,
                None if is_css_wide_keyword(value) => {}
                None => log::debug!("ignoring invalid opacity value {value:?}; using 1"),
            }
        }
        if let Some(value) = get("backdrop-filter")
            && let Some(blur) = parse_backdrop_blur(value)
        {
            style.backdrop_blur = blur;
        }
        if let Some(value) = get("z-index") {
            match value.parse::<i32>() {
                Ok(z) => style.z_index = Some(z),
                Err(_) if value.eq_ignore_ascii_case("auto") || is_css_wide_keyword(value) => {}
                Err(_) => log::debug!("ignoring invalid z-index value {value:?}; using auto"),
            }
        }
        style.nowrap = get("white-space").is_some_and(|v| v.eq_ignore_ascii_case("nowrap"));
        if let Some(value) = get("font-size") {
            match css::values::compute_font_size(value, root_font_size, root_font_size) {
                Some(size) => style.font_size = size,
                None => log::debug!(
                    "ignoring invalid font-size value {value:?}; using {}px",
                    style.font_size
                ),
            }
        }
        if let Some(value) = get("letter-spacing") {
            if value.eq_ignore_ascii_case("normal") {
                style.letter_spacing = 0.0;
            } else if let Some(spacing) = parse_length(value)
                .map(|length| {
                    length.to_px(&LengthContext {
                        font_size: style.font_size,
                        root_font_size,
                        viewport_width: viewport.width,
                        viewport_height: viewport.height,
                    })
                })
                .filter(|spacing| spacing.is_finite())
            {
                style.letter_spacing = spacing;
            } else {
                log::debug!("ignoring invalid letter-spacing value {value:?}");
            }
        }
        if let Some(value) = get("line-height")
            && let Some(line_height) = LineHeight::parse(
                value,
                &LengthContext {
                    font_size: style.font_size,
                    root_font_size,
                    viewport_width: viewport.width,
                    viewport_height: viewport.height,
                },
                style.font_size,
            )
        {
            style.line_height = line_height;
        }
        if let Some(value) = get("font-family") {
            style.font_families = css::parse_font_family_list(value).into();
        }
        if let Some(value) = get("font-weight") {
            match css::fonts::parse_font_weight(value) {
                Some(weight) => style.font_weight = weight,
                None => log::debug!("ignoring invalid font-weight value {value:?}; using 400"),
            }
        }
        style.font_italic = get("font-style").is_some_and(css::fonts::is_italic);
        if let Some(value) = get("color") {
            match css::parse_color(value) {
                Some(color) => style.color = color,
                // Transparent text is laid out but paints nothing, as when a
                // CSS animation fades text in from `transparent`.
                None if value.eq_ignore_ascii_case("transparent") => {
                    style.color = CssColor {
                        a: 0,
                        ..style.color
                    };
                }
                None if is_no_color_keyword(value) => {}
                None => log::debug!("ignoring invalid color value {value:?}; using the default"),
            }
        }
        if let Some(value) = get("object-fit") {
            match ObjectFit::parse(value) {
                Some(fit) => style.object_fit = fit,
                None => log::debug!("ignoring unsupported object-fit value {value:?}"),
            }
        }
        if let Some(value) = get("text-transform") {
            match TextTransform::parse(value) {
                Some(transform) => style.text_transform = transform,
                None => log::debug!("ignoring unsupported text-transform value {value:?}"),
            }
        }
        if let Some(value) = get("text-decoration-line") {
            style.text_decoration = value
                .split_ascii_whitespace()
                .filter(|line| matches!(*line, "underline" | "overline" | "line-through"))
                .map(str::to_owned)
                .collect();
        }
        if let Some(value) = get("text-decoration-skip-ink") {
            match value.trim().to_ascii_lowercase().as_str() {
                "auto" => style.text_decoration_skip_ink = true,
                "none" => style.text_decoration_skip_ink = false,
                _ => log::debug!("ignoring unsupported text-decoration-skip-ink value {value:?}"),
            }
        }
        style.text_align = TextAlign::compute(get("text-align"), parent_text_align);
        style.block_align = BlockAlign::parse(get("text-align"));
        style.appearance_none = get("appearance")
            .or_else(|| get("-webkit-appearance"))
            .is_some_and(|value| value.eq_ignore_ascii_case("none"));
        style.native_appearance =
            !style.appearance_none && get(css::AUTHOR_STYLED_PROPERTY).is_none_or(str::is_empty);
        style.table_role = get("display").map_or(TableRole::None, TableRole::parse);
        style.border_collapse =
            get("border-collapse").is_some_and(|value| value.eq_ignore_ascii_case("collapse"));
        style.caption_bottom =
            get("caption-side").is_some_and(|value| value.eq_ignore_ascii_case("bottom"));
        style.vertical_align = match get("vertical-align")
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("top") => VerticalAlign::Top,
            Some("middle") => VerticalAlign::Middle,
            Some("bottom") => VerticalAlign::Bottom,
            Some("text-top") => VerticalAlign::TextTop,
            Some("text-bottom") => VerticalAlign::TextBottom,
            _ => VerticalAlign::Baseline,
        };
        if let Some(value) = get("position") {
            match Position::parse(value) {
                Some(position) => style.position = position,
                None if is_css_wide_keyword(value) => {}
                None => log::debug!("ignoring invalid position value {value:?}; using static"),
            }
        }
        if let Some(value) = get("float") {
            match Float::parse(value) {
                Some(float) => style.float = float,
                None if is_css_wide_keyword(value) => {}
                None => log::debug!("ignoring invalid float value {value:?}; using none"),
            }
        }
        if let Some(value) = get("clear") {
            match Clear::parse(value) {
                Some(clear) => style.clear = clear,
                None if is_css_wide_keyword(value) => {}
                None => log::debug!("ignoring invalid clear value {value:?}; using none"),
            }
        }
        // CSS 2.2 §9.7: absolute positioning wins over floating, and both
        // blockify the display type. `display: contents` generates no box,
        // so there is nothing to blockify.
        if style.is_absolutely_positioned() {
            style.float = Float::None;
        }
        if style.is_out_of_flow()
            && let Display::Box { outside, inside } = style.display
        {
            style.blockified_from_inline = outside == DisplayOutside::Inline;
            style.display = Display::Box {
                outside: DisplayOutside::Block,
                inside,
            };
        }
        if let Some(value) = get("background-color") {
            style.background_color = if value.eq_ignore_ascii_case("currentcolor") {
                Some(style.color)
            } else {
                css::parse_color(value)
            };
            if style.background_color.is_none() && !is_no_color_keyword(value) {
                log::debug!("ignoring invalid background-color value {value:?}; using transparent");
            }
        }
        let flex_direction = get("flex-direction").map(str::to_ascii_lowercase);
        style.flex_column = matches!(flex_direction.as_deref(), Some("column" | "column-reverse"));
        style.flex_main_reverse = matches!(
            flex_direction.as_deref(),
            Some("row-reverse" | "column-reverse")
        );
        style.direction_rtl =
            get("direction").is_some_and(|value| value.eq_ignore_ascii_case("rtl"));
        let writing_mode = get("writing-mode").map(str::to_ascii_lowercase);
        style.writing_mode_vertical = matches!(
            writing_mode.as_deref(),
            Some("vertical-rl" | "vertical-lr" | "sideways-rl" | "sideways-lr")
        );
        style.writing_mode_vertical_rl =
            matches!(writing_mode.as_deref(), Some("vertical-rl" | "sideways-rl"));
        style.flex_align_self = get("align-self")
            .filter(|value| {
                matches!(
                    value.to_ascii_lowercase().as_str(),
                    "auto"
                        | "normal"
                        | "stretch"
                        | "flex-start"
                        | "start"
                        | "self-start"
                        | "center"
                        | "flex-end"
                        | "end"
                        | "self-end"
                        | "baseline"
                        | "first baseline"
                        | "last baseline"
                        | "safe center"
                        | "unsafe center"
                        | "safe flex-end"
                        | "unsafe flex-end"
                        | "safe end"
                        | "unsafe end"
                        | "safe start"
                        | "unsafe start"
                        | "safe self-start"
                        | "unsafe self-start"
                        | "safe self-end"
                        | "unsafe self-end"
                        | "left"
                        | "right"
                )
            })
            .unwrap_or("auto")
            .to_ascii_lowercase();
        style.flex_align_items = get("align-items")
            .filter(|value| {
                matches!(
                    value.to_ascii_lowercase().as_str(),
                    "normal"
                        | "stretch"
                        | "flex-start"
                        | "start"
                        | "self-start"
                        | "center"
                        | "flex-end"
                        | "end"
                        | "self-end"
                        | "baseline"
                        | "first baseline"
                        | "last baseline"
                        | "safe center"
                        | "unsafe center"
                        | "safe flex-end"
                        | "unsafe flex-end"
                        | "safe end"
                        | "unsafe end"
                        | "safe start"
                        | "unsafe start"
                        | "safe self-start"
                        | "unsafe self-start"
                        | "safe self-end"
                        | "unsafe self-end"
                        | "left"
                        | "right"
                )
            })
            .unwrap_or("stretch")
            .to_ascii_lowercase();
        style.flex_justify_content = get("justify-content")
            .filter(|value| {
                matches!(
                    value.to_ascii_lowercase().as_str(),
                    "flex-start"
                        | "start"
                        | "center"
                        | "flex-end"
                        | "end"
                        | "space-between"
                        | "space-around"
                        | "space-evenly"
                )
            })
            .unwrap_or("flex-start")
            .to_ascii_lowercase();
        let wrap = get("flex-wrap").map(str::to_ascii_lowercase);
        style.flex_wrap = matches!(wrap.as_deref(), Some("wrap" | "wrap-reverse"));
        style.flex_wrap_reverse = wrap.as_deref() == Some("wrap-reverse");
        style.flex_align_content = get("align-content")
            .filter(|value| {
                matches!(
                    value.to_ascii_lowercase().as_str(),
                    "normal"
                        | "stretch"
                        | "flex-start"
                        | "start"
                        | "flex-end"
                        | "end"
                        | "center"
                        | "space-between"
                        | "space-around"
                        | "space-evenly"
                )
            })
            .unwrap_or("normal")
            .to_ascii_lowercase();
        style.order = get("order")
            .and_then(|value| value.trim().parse::<i32>().ok())
            .unwrap_or(0);
        style.flex_grow = get("flex-grow")
            .and_then(|value| value.parse::<f32>().ok())
            .filter(|value| value.is_finite() && *value >= 0.0)
            .unwrap_or(0.0);
        style.flex_shrink = get("flex-shrink")
            .and_then(|value| value.parse::<f32>().ok())
            .filter(|value| value.is_finite() && *value >= 0.0)
            .unwrap_or(1.0);

        let context = LengthContext {
            font_size: style.font_size,
            root_font_size,
            viewport_width: viewport.width,
            viewport_height: viewport.height,
        };
        if let Some(value) = get("object-position") {
            match parse_object_position(value, &context) {
                Some(position) => style.object_position = position,
                None if is_css_wide_keyword(value) => {}
                None => log::debug!("ignoring unsupported object-position value {value:?}"),
            }
        }
        if let Some(value) = get("border-spacing") {
            let lengths: Vec<f32> = value
                .split_ascii_whitespace()
                .map(|part| parse_length(part).map(|length| length.to_px(&context)))
                .collect::<Option<Vec<_>>>()
                .unwrap_or_default();
            match lengths.as_slice() {
                [both] if *both >= 0.0 => style.border_spacing = (*both, *both),
                [x, y] if *x >= 0.0 && *y >= 0.0 => style.border_spacing = (*x, *y),
                _ => log::debug!("ignoring invalid border-spacing value {value:?}"),
            }
        }
        // Percentages refer to the element's own line-height; `normal` is
        // approximated as 1.2em because font metrics are unavailable here.
        let line_height_px = match style.line_height {
            LineHeight::Normal => style.font_size * 1.2,
            LineHeight::Number(number) => style.font_size * number,
            LineHeight::Length(length) => length,
        };
        style.vertical_align_offset =
            get("vertical-align").map_or(0.0, |value| match value.to_ascii_lowercase().as_str() {
                // Keyword alignment is in `vertical_align`, resolved during
                // line layout.
                "baseline" | "initial" | "inherit" | "unset" | "middle" | "text-top" | "top"
                | "text-bottom" | "bottom" => 0.0,
                "sub" => style.font_size * 0.2,
                "super" => -style.font_size * 0.4,
                _ => parse_length(value)
                    .map(|length| -length.to_px(&context))
                    .or_else(|| {
                        parse_percentage(value).map(|percent| -line_height_px * percent / 100.0)
                    })
                    .filter(|offset| offset.is_finite())
                    .unwrap_or(0.0),
            });
        let dimension = |property: &str, allow_auto: bool, allow_negative: bool| {
            let value = get(property)?;
            if matches!(property, "width" | "min-width" | "max-width") {
                match value.to_ascii_lowercase().as_str() {
                    "min-content" => return Some(Dimension::MinContent),
                    "max-content" => return Some(Dimension::MaxContent),
                    "fit-content" => return Some(Dimension::FitContent),
                    _ => {}
                }
            }
            if value.eq_ignore_ascii_case("auto") {
                if !allow_auto {
                    log::debug!("ignoring invalid {property} value {value:?}; using 0");
                }
                return allow_auto.then_some(Dimension::Auto);
            }
            if ["calc(", "min(", "max(", "clamp("].iter().any(|name| {
                value
                    .get(..name.len())
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(name))
            }) {
                return match css::values::parse_calc_expression(value, &context) {
                    Some(expr) => match expr.as_linear() {
                        Some((px, 0.0)) => {
                            (allow_negative || px >= 0.0).then_some(Dimension::Px(px))
                        }
                        Some((px, percent)) => Some(Dimension::Calc { px, percent }),
                        None if expr.has_percent() => Some(Dimension::Expr(intern_calc(expr))),
                        None => {
                            let px = expr.resolve(0.0);
                            (allow_negative || px >= 0.0).then_some(Dimension::Px(px))
                        }
                    },
                    None => {
                        log::debug!("ignoring unsupported {property} value {value:?}");
                        None
                    }
                };
            }
            let (parsed, amount) = match parse_percentage(value) {
                Some(percent) => (Dimension::Percent(percent), percent),
                None => {
                    let Some(length) = parse_length(value) else {
                        log::debug!(
                            "ignoring invalid {property} value {value:?}; using the initial value"
                        );
                        return None;
                    };
                    let px = length.to_px(&context);
                    (Dimension::Px(px), px)
                }
            };
            if !allow_negative && amount < 0.0 {
                log::debug!(
                    "ignoring negative {property} value {value:?}; using the initial value"
                );
                return None;
            }
            Some(parsed)
        };
        style.flex_basis = dimension("flex-basis", true, false).unwrap_or(Dimension::Auto);
        if ["transform", "rotate", "translate", "scale"]
            .iter()
            .any(|property| get(property).is_some())
        {
            // The effective transform is translate * rotate * scale *
            // transform (CSS Transforms 2 §6), the first being outermost.
            let translate = get("translate")
                .and_then(|value| crate::transform::parse_translate(value, &context))
                .unwrap_or_default();
            let scale = get("scale")
                .and_then(crate::transform::parse_scale)
                .unwrap_or_default();
            let rotate = get("rotate")
                .and_then(crate::transform::parse_rotate)
                .unwrap_or_default();
            let transform = get("transform")
                .and_then(|value| crate::transform::parse_transform(value, &context))
                .unwrap_or_default();
            if !translate.is_empty()
                || !rotate.is_empty()
                || !scale.is_empty()
                || !transform.is_empty()
            {
                let origin = get("transform-origin")
                    .and_then(|origin| {
                        let parsed = crate::transform::parse_transform_origin(origin, &context);
                        if parsed.is_none() && !is_css_wide_keyword(origin) {
                            log::debug!(
                                "ignoring invalid transform-origin value {origin:?}; using center"
                            );
                        }
                        parsed
                    })
                    .unwrap_or((
                        LengthPercentage::Percent(50.0),
                        LengthPercentage::Percent(50.0),
                    ));
                style.transform = Some(crate::Transform {
                    functions: translate
                        .into_iter()
                        .chain(rotate)
                        .chain(scale)
                        .chain(transform)
                        .collect(),
                    origin,
                });
            }
        }
        let side = |prefix: &str, allow_auto: bool, allow_negative: bool| {
            Sides::from_array(["top", "right", "bottom", "left"].map(|side| {
                dimension(&format!("{prefix}-{side}"), allow_auto, allow_negative)
                    .unwrap_or(Dimension::Px(0.0))
            }))
        };
        style.margin = side("margin", true, true);
        style.inset = Sides::from_array(
            ["top", "right", "bottom", "left"]
                .map(|property| dimension(property, true, true).unwrap_or(Dimension::Auto)),
        );
        style.padding = side("padding", false, false);
        style.width = dimension("width", true, false).unwrap_or(Dimension::Auto);
        style.height = dimension("height", true, false).unwrap_or(Dimension::Auto);
        style.aspect_ratio = get("aspect-ratio").and_then(|value| {
            let value = value.trim();
            let ratio = if value.eq_ignore_ascii_case("auto") {
                None
            } else {
                let ratio = value.strip_prefix("auto ").unwrap_or(value);
                let (width, height) = ratio.split_once('/').unwrap_or((ratio, "1"));
                match (width.trim().parse::<f32>(), height.trim().parse::<f32>()) {
                    (Ok(width), Ok(height)) if width > 0.0 && height > 0.0 => {
                        let ratio = width / height;
                        ratio.is_finite().then_some(ratio)
                    }
                    _ => None,
                }
            };
            if ratio.is_none() && !value.eq_ignore_ascii_case("auto") {
                log::debug!("ignoring invalid aspect-ratio value {value:?}");
            }
            ratio
        });
        // Store the numeric fallback here and retain whether the flex
        // automatic minimum applies in the flags below. `max-*: none` is
        // stored as `Auto` (no maximum).
        style.min_width = dimension("min-width", true, false)
            .filter(|value| *value != Dimension::Auto)
            .unwrap_or(Dimension::Px(0.0));
        style.min_height = dimension("min-height", true, false)
            .filter(|value| *value != Dimension::Auto)
            .unwrap_or(Dimension::Px(0.0));
        style.min_width_auto =
            get("min-width").is_none_or(|value| value.eq_ignore_ascii_case("auto"));
        style.min_height_auto =
            get("min-height").is_none_or(|value| value.eq_ignore_ascii_case("auto"));
        let max = |property: &str| {
            if get(property).is_some_and(|value| value.eq_ignore_ascii_case("none")) {
                return Dimension::Auto;
            }
            dimension(property, false, false).unwrap_or(Dimension::Auto)
        };
        style.max_width = max("max-width");
        style.max_height = max("max-height");
        style.border_radius = Corners::from_array(
            ["top-left", "top-right", "bottom-right", "bottom-left"].map(|corner| {
                let property = format!("border-{corner}-radius");
                get(&property)
                    .and_then(|value| {
                        let radius = parse_corner_radius(value, &context);
                        if radius.is_none() && !is_css_wide_keyword(value) {
                            log::debug!("ignoring invalid {property} value {value:?}; using 0");
                        }
                        radius
                    })
                    .unwrap_or_default()
            }),
        );
        let sides = ["top", "right", "bottom", "left"];
        style.borders.border_style = Sides::from_array(sides.map(|side| {
            get(&format!("border-{side}-style"))
                .unwrap_or("none")
                .to_ascii_lowercase()
        }));
        style.borders.border_width = Sides::from_array(sides.map(|side| {
            let line = get(&format!("border-{side}-style")).unwrap_or("none");
            if !matches!(
                line.to_ascii_lowercase().as_str(),
                "solid" | "dashed" | "dotted" | "double" | "groove" | "ridge" | "inset" | "outset"
            ) {
                return 0.0;
            }
            let value = get(&format!("border-{side}-width")).unwrap_or("medium");
            match value.to_ascii_lowercase().as_str() {
                "thin" => 1.0,
                "thick" => 5.0,
                "medium" | "initial" | "unset" => 3.0,
                _ => parse_length(value)
                    .map(|v| v.to_px(&context))
                    .filter(|v| v.is_finite() && *v >= 0.0)
                    .unwrap_or(3.0),
            }
        }));
        style.borders.border_color = Sides::from_array(sides.map(|side| {
            let property = format!("border-{side}-color");
            match get(&property) {
                None => style.color,
                Some(value) if value.eq_ignore_ascii_case("transparent") => CssColor {
                    a: 0,
                    ..style.color
                },
                Some(value) => css::parse_color(value).unwrap_or_else(|| {
                    if !is_no_color_keyword(value) {
                        log::debug!(
                            "ignoring invalid {property} value {value:?}; using currentcolor"
                        );
                    }
                    style.color
                }),
            }
        }));
        style.outline_style = get("outline-style").unwrap_or("none").to_ascii_lowercase();
        style.outline_width = match get("outline-width").unwrap_or("medium") {
            "thin" => 1.0,
            "thick" => 5.0,
            "medium" => 3.0,
            value => parse_length(value)
                .map(|length| length.to_px(&context))
                .filter(|width| width.is_finite() && *width >= 0.0)
                .unwrap_or(3.0),
        };
        style.outline_color = get("outline-color")
            .and_then(|value| {
                value
                    .eq_ignore_ascii_case("currentcolor")
                    .then_some(style.color)
                    .or_else(|| css::parse_color(value))
            })
            .unwrap_or(style.color);
        style.outline_offset = get("outline-offset")
            .and_then(parse_length)
            .map(|length| length.to_px(&context))
            .filter(|offset| offset.is_finite())
            .unwrap_or(0.0);
        let gap_length = |value: &str| {
            parse_length(value)
                .map(|length| length.to_px(&context))
                .filter(|value| value.is_finite() && *value >= 0.0)
        };
        // `gap` is `<row-gap> <column-gap>?`; a single value sets both.
        let (gap_row, gap_column) = get("gap")
            .map(|value| {
                let mut parts = value.split_whitespace();
                let row = parts.next().and_then(gap_length);
                let column = match parts.next() {
                    Some(part) => gap_length(part),
                    None => row,
                };
                if parts.next().is_some() {
                    (None, None)
                } else {
                    (row, column)
                }
            })
            .unwrap_or((None, None));
        style.row_gap = get("row-gap")
            .and_then(gap_length)
            .or(gap_row)
            .unwrap_or(0.0);
        style.column_gap = get("column-gap")
            .and_then(gap_length)
            .or(gap_column)
            .unwrap_or(0.0);
        style.grid = crate::grid::GridStyle::from_declarations(get, &context);
        if let Some(value) = get("box-sizing") {
            match BoxSizing::parse(value) {
                Some(sizing) => style.box_sizing = sizing,
                None if is_css_wide_keyword(value) => {}
                None => {
                    log::debug!("ignoring invalid box-sizing value {value:?}; using content-box")
                }
            }
        }
        if let Some(value) = get("background-clip") {
            match crate::background::parse_color_clip(value) {
                Some(clip) => style.background_color_clip = clip,
                None if is_css_wide_keyword(value) => {}
                None => log::debug!("ignoring invalid background-clip value {value:?}"),
            }
        }
        if let Some(value) = get("background-image") {
            match parse_background_image(value, &context, style.color) {
                Some(images) => {
                    let get = |property: &str| get(property).map(str::to_owned);
                    style.background_layers = build_layers(images, get, &context).into();
                }
                None if is_css_wide_keyword(value) => {}
                None => {
                    log::debug!("ignoring invalid background-image value {value:?}; using none")
                }
            }
        }
        style.effects = crate::effects::parse(
            &get,
            style.is_absolutely_positioned(),
            &context,
            style.color,
        );
        if let Some(value) = get("box-shadow") {
            match parse_box_shadow(value, &context, style.color) {
                Some(shadows) => style.box_shadow = shadows.into(),
                None if is_css_wide_keyword(value) => {}
                None => log::debug!("ignoring invalid box-shadow value {value:?}; using none"),
            }
        }
        if let Some(value) = get("filter") {
            match crate::filter::parse_filter(value, &context, style.color) {
                Some(functions) => style.filter = functions.into(),
                None if is_css_wide_keyword(value) => {}
                None => log::debug!("ignoring invalid filter value {value:?}; using none"),
            }
        }
        style
    }

    /// Combined padding and border edges in CSS pixels for layout arithmetic.
    pub(crate) fn outer_edges(&self, basis: Option<f32>) -> crate::Edges {
        let p = self.padding.map(|v| v.resolve_or_zero(basis));
        let b = self.borders.border_width;
        crate::Edges {
            top: p.top + b.top,
            right: p.right + b.right,
            bottom: p.bottom + b.bottom,
            left: p.left + b.left,
        }
    }

    /// The used content-box width for a `width` (or `min-width` /
    /// `max-width`) value `size` resolved against `cb_width`.
    ///
    /// With `box-sizing: border-box` the horizontal padding and borders are subtracted,
    /// never going below zero. Returns `None` when `size` is `auto` or an
    /// unresolvable percentage.
    pub(crate) fn content_width_for(&self, size: Dimension, cb_width: Option<f32>) -> Option<f32> {
        let width = size.resolve(cb_width)?;
        Some(match self.box_sizing {
            BoxSizing::ContentBox => width,
            BoxSizing::BorderBox => (width - self.outer_edges(cb_width).horizontal()).max(0.0),
        })
    }

    /// The used content-box height for a `height` (or `min-height` /
    /// `max-height`) value `size` resolved against `cb_height`.
    ///
    /// Padding percentages resolve against `cb_width`, as in CSS. With
    /// `box-sizing: border-box` the vertical padding and borders are subtracted, never
    /// going below zero.
    pub(crate) fn content_height_for(
        &self,
        size: Dimension,
        cb_width: Option<f32>,
        cb_height: Option<f32>,
    ) -> Option<f32> {
        let height = size.resolve(cb_height)?;
        Some(match self.box_sizing {
            BoxSizing::ContentBox => height,
            BoxSizing::BorderBox => (height - self.outer_edges(cb_width).vertical()).max(0.0),
        })
    }

    /// The used content-box width from `width`; see
    /// [`ComputedStyle::content_width_for`].
    pub(crate) fn content_width(&self, cb_width: Option<f32>) -> Option<f32> {
        self.content_width_for(self.width, cb_width)
    }

    /// The used content-box height from `height`; see
    /// [`ComputedStyle::content_height_for`].
    pub(crate) fn content_height(
        &self,
        cb_width: Option<f32>,
        cb_height: Option<f32>,
    ) -> Option<f32> {
        self.content_height_for(self.height, cb_width, cb_height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_strings_are_unquoted_and_unescaped() {
        assert_eq!(parse_content("\"SUCCESS\"").as_deref(), Some("SUCCESS"));
        assert_eq!(parse_content("'it\\'s'").as_deref(), Some("it's"));
        assert_eq!(parse_content("\"\\201C x\"").as_deref(), Some("\u{201C}x"));
        assert_eq!(parse_content("\"a\" \"b\"").as_deref(), Some("ab"));
        assert_eq!(parse_content("\"\"").as_deref(), Some(""));
        assert_eq!(parse_content("none"), None);
        assert_eq!(parse_content("NORMAL"), None);
        assert_eq!(parse_content("attr(title)"), None);
        assert_eq!(parse_content("open-quote \"x\"").as_deref(), Some("x"));
    }
    use crate::Size;

    fn style(declarations: &[(&str, &str)]) -> ComputedStyle {
        let declarations = declarations
            .iter()
            .map(|(property, value)| Declaration {
                property: (*property).into(),
                value: (*value).into(),
            })
            .collect::<Vec<_>>();
        ComputedStyle::from_declarations(
            &declarations,
            16.0,
            Size {
                width: 800.0,
                height: 600.0,
            },
            || TextAlign::Right,
        )
    }

    #[test]
    fn text_align_parses_keywords_and_match_parent() {
        assert_eq!(style(&[]).text_align, TextAlign::Start);
        assert_eq!(
            style(&[("text-align", "CENTER")]).text_align,
            TextAlign::Center
        );
        assert_eq!(
            style(&[("text-align", "-webkit-right")]).text_align,
            TextAlign::Right
        );
        assert_eq!(
            style(&[("text-align", "justify")]).text_align,
            TextAlign::Justify
        );
        assert_eq!(
            style(&[("text-align", "match-parent")]).text_align,
            TextAlign::Right
        );
        assert_eq!(
            style(&[("text-align", "middle")]).text_align,
            TextAlign::Start
        );
    }

    #[test]
    fn display_defaults_to_inline_and_parses_both_syntaxes() {
        assert_eq!(style(&[]).display, Display::INLINE);
        assert_eq!(
            style(&[("display", "inline-block")]).display,
            Display::Box {
                outside: DisplayOutside::Inline,
                inside: DisplayInside::FlowRoot
            }
        );
        assert_eq!(
            style(&[("display", "block flow-root")]).display,
            Display::Box {
                outside: DisplayOutside::Block,
                inside: DisplayInside::FlowRoot
            }
        );
        assert_eq!(style(&[("display", "bogus")]).display, Display::INLINE);
    }

    #[test]
    fn display_preserves_independent_layout_modes() {
        assert!(matches!(
            style(&[("display", "flex")]).display,
            Display::Box {
                inside: DisplayInside::Flex,
                ..
            }
        ));
        assert!(matches!(
            style(&[("display", "grid")]).display,
            Display::Box {
                inside: DisplayInside::Grid,
                ..
            }
        ));
        assert!(matches!(
            style(&[("display", "table")]).display,
            Display::Box {
                inside: DisplayInside::Table,
                ..
            }
        ));
        assert!(matches!(
            style(&[("display", "inline-grid")]).display,
            Display::Box {
                outside: DisplayOutside::Inline,
                inside: DisplayInside::Grid,
            }
        ));
    }

    #[test]
    fn justify_items_parses_supported_alignment_keywords() {
        for value in [
            "normal", "stretch", "start", "end", "center", "left", "right",
        ] {
            assert_eq!(style(&[("justify-items", value)]).grid.justify_items, value);
        }
        assert_eq!(
            style(&[("justify-items", "bogus")]).grid.justify_items,
            "normal"
        );
    }

    #[test]
    fn border_radius_longhands_parse_lengths_and_percentages() {
        let style = style(&[
            ("font-size", "10px"),
            ("border-top-left-radius", "3px"),
            ("border-top-right-radius", "1em 50%"),
            ("border-bottom-right-radius", "-2px"),
            ("border-bottom-left-radius", "inherit"),
        ]);
        let radius = style.border_radius;
        assert_eq!(
            radius.top_left,
            CornerRadius {
                horizontal: LengthPercentage::Px(3.0),
                vertical: LengthPercentage::Px(3.0)
            }
        );
        assert_eq!(
            radius.top_right,
            CornerRadius {
                horizontal: LengthPercentage::Px(10.0),
                vertical: LengthPercentage::Percent(50.0)
            }
        );
        assert_eq!(radius.bottom_right, CornerRadius::default());
        assert_eq!(radius.bottom_left, CornerRadius::default());
    }

    #[test]
    fn position_float_and_insets_parse_and_blockify() {
        let plain = style(&[]);
        assert_eq!(plain.position, Position::Static);
        assert_eq!(plain.float, Float::None);
        assert_eq!(plain.inset.top, Dimension::Auto);

        let absolute = style(&[
            ("position", "ABSOLUTE"),
            ("float", "left"),
            ("top", "-5px"),
            ("left", "10%"),
        ]);
        assert_eq!(absolute.position, Position::Absolute);
        assert_eq!(absolute.float, Float::None);
        assert_eq!(absolute.inset.top, Dimension::Px(-5.0));
        assert_eq!(absolute.inset.left, Dimension::Percent(10.0));
        assert_eq!(absolute.inset.right, Dimension::Auto);
        assert!(absolute.blockified_from_inline);
        assert!(matches!(
            absolute.display,
            Display::Box {
                outside: DisplayOutside::Block,
                ..
            }
        ));

        let floated = style(&[("display", "inline-block"), ("float", "inline-end")]);
        assert_eq!(floated.float, Float::Right);
        assert_eq!(
            floated.display,
            Display::Box {
                outside: DisplayOutside::Block,
                inside: DisplayInside::FlowRoot
            }
        );
        assert_eq!(style(&[("position", "bogus")]).position, Position::Static);
        assert_eq!(style(&[("float", "middle")]).float, Float::None);
        assert_eq!(
            style(&[("position", "-webkit-sticky")]).position,
            Position::Sticky
        );
    }

    #[test]
    fn em_lengths_use_the_elements_own_font_size() {
        let style = style(&[("font-size", "32px"), ("margin-top", "0.5em")]);
        assert_eq!(style.margin.top, Dimension::Px(16.0));
    }

    #[test]
    fn negative_padding_and_sizes_are_invalid_but_negative_margins_are_not() {
        let style = style(&[
            ("padding-left", "-4px"),
            ("width", "-1px"),
            ("margin-left", "-4px"),
        ]);
        assert_eq!(style.padding.left, Dimension::Px(0.0));
        assert_eq!(style.width, Dimension::Auto);
        assert_eq!(style.margin.left, Dimension::Px(-4.0));
    }
}
