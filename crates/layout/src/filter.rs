//! `filter` values (Filter Effects 1 §5).

use crate::shadow::split_top_level;
use css::CssColor;
use css::values::{LengthContext, parse_length, parse_percentage};

/// One function from a computed `filter` list.
///
/// Amounts follow the specification: a number, or a percentage divided by
/// 100. `opacity`, `grayscale`, `sepia` and `invert` are clamped to `0..=1`
/// while parsing; `brightness`, `contrast` and `saturate` may exceed 1.
/// Lengths are CSS pixels and never negative.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FilterFunction {
    /// `opacity()`: multiplies alpha by the amount, from 0 to 1.
    Opacity(f32),
    /// `brightness()`: multiplies each color channel; 1 is unchanged.
    Brightness(f32),
    /// `contrast()`: scales channels around mid-gray; 1 is unchanged.
    Contrast(f32),
    /// `grayscale()`: mixes toward luminance, from 0 to 1.
    Grayscale(f32),
    /// `sepia()`: mixes toward a sepia tone, from 0 to 1.
    Sepia(f32),
    /// `saturate()`: scales saturation; 1 is unchanged.
    Saturate(f32),
    /// `invert()`: mixes toward inverted colors, from 0 to 1.
    Invert(f32),
    /// `hue-rotate()`: rotates hue by this many degrees.
    HueRotate(f32),
    /// `blur()`: Gaussian blur with this standard deviation in CSS pixels.
    Blur(f32),
    /// `drop-shadow()`: a blurred, offset, colored copy of the alpha mask
    /// drawn beneath the content.
    DropShadow {
        /// Horizontal offset in CSS pixels; positive moves right.
        offset_x: f32,
        /// Vertical offset in CSS pixels; positive moves down.
        offset_y: f32,
        /// Standard deviation of the blur in CSS pixels.
        blur: f32,
        /// Shadow color with straight alpha.
        color: CssColor,
    },
}

impl FilterFunction {
    /// How far, in CSS pixels, the function can paint beyond the content's
    /// bounds in any direction.
    pub fn reach(&self) -> f32 {
        match *self {
            Self::Blur(sigma) => 3.0 * sigma,
            Self::DropShadow {
                offset_x,
                offset_y,
                blur,
                ..
            } => offset_x.abs().max(offset_y.abs()) + 3.0 * blur,
            _ => 0.0,
        }
    }
}

/// Parses a computed `filter` value into its functions, in order.
///
/// Returns an empty list for `none`, and `None` for an invalid value
/// (unknown function, `url()` reference, bad argument), which makes the whole
/// declaration invalid. `current_color` is the `drop-shadow()` default.
pub(crate) fn parse_filter(
    value: &str,
    context: &LengthContext,
    current_color: CssColor,
) -> Option<Vec<FilterFunction>> {
    let value = value.trim();
    if value.eq_ignore_ascii_case("none") {
        return Some(Vec::new());
    }
    let parts = split_top_level(value, ' ');
    if parts.is_empty() {
        return None;
    }
    parts
        .into_iter()
        .map(|part| parse_function(part, context, current_color))
        .collect()
}

fn amount(text: &str) -> Option<f32> {
    let text = text.trim();
    let value = match parse_percentage(text) {
        Some(percent) => percent / 100.0,
        None => text.parse::<f32>().ok()?,
    };
    (value.is_finite() && value >= 0.0).then_some(value)
}

fn length(text: &str, context: &LengthContext) -> Option<f32> {
    let text = text.trim();
    if text == "0" {
        return Some(0.0);
    }
    parse_length(text).map(|length| length.to_px(context))
}

fn angle(text: &str) -> Option<f32> {
    let text = text.trim().to_ascii_lowercase();
    if text == "0" {
        return Some(0.0);
    }
    let (number, scale) = if let Some(n) = text.strip_suffix("deg") {
        (n, 1.0)
    } else if let Some(n) = text.strip_suffix("grad") {
        (n, 0.9)
    } else if let Some(n) = text.strip_suffix("rad") {
        (n, 180.0 / std::f32::consts::PI)
    } else if let Some(n) = text.strip_suffix("turn") {
        (n, 360.0)
    } else {
        return None;
    };
    let value = number.trim().parse::<f32>().ok()? * scale;
    value.is_finite().then_some(value)
}

fn parse_function(
    text: &str,
    context: &LengthContext,
    current_color: CssColor,
) -> Option<FilterFunction> {
    let open = text.find('(')?;
    let inner = text[open + 1..].strip_suffix(')')?.trim();
    let name = text[..open].trim().to_ascii_lowercase();
    // An omitted argument is the function's default amount.
    let number = |default: f32| {
        if inner.is_empty() {
            Some(default)
        } else {
            amount(inner)
        }
    };
    Some(match name.as_str() {
        "opacity" => FilterFunction::Opacity(number(1.0)?.min(1.0)),
        "grayscale" => FilterFunction::Grayscale(number(1.0)?.min(1.0)),
        "sepia" => FilterFunction::Sepia(number(1.0)?.min(1.0)),
        "invert" => FilterFunction::Invert(number(1.0)?.min(1.0)),
        "brightness" => FilterFunction::Brightness(number(1.0)?),
        "contrast" => FilterFunction::Contrast(number(1.0)?),
        "saturate" => FilterFunction::Saturate(number(1.0)?),
        "hue-rotate" => {
            FilterFunction::HueRotate(if inner.is_empty() { 0.0 } else { angle(inner)? })
        }
        "blur" => {
            let radius = if inner.is_empty() {
                0.0
            } else {
                length(inner, context)?
            };
            (radius >= 0.0).then_some(FilterFunction::Blur(radius))?
        }
        "drop-shadow" => {
            let mut lengths = Vec::new();
            let mut color = None;
            for token in split_top_level(inner, ' ') {
                if let Some(value) = length(token, context) {
                    if lengths.len() == 3 {
                        return None;
                    }
                    lengths.push(value);
                } else if color.is_none() {
                    color = Some(if token.eq_ignore_ascii_case("currentcolor") {
                        current_color
                    } else {
                        css::parse_color(token)?
                    });
                } else {
                    return None;
                }
            }
            let [offset_x, offset_y, blur] = match lengths[..] {
                [x, y] => [x, y, 0.0],
                [x, y, blur] => [x, y, blur],
                _ => return None,
            };
            if blur < 0.0 {
                return None;
            }
            FilterFunction::DropShadow {
                offset_x,
                offset_y,
                blur,
                color: color.unwrap_or(current_color),
            }
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(value: &str) -> Option<Vec<FilterFunction>> {
        let context = LengthContext {
            font_size: 10.0,
            root_font_size: 16.0,
            viewport_width: 800.0,
            viewport_height: 600.0,
        };
        parse_filter(value, &context, css::parse_color("black").unwrap())
    }

    #[test]
    fn parses_sequences_in_order() {
        assert_eq!(
            parse("grayscale(50%) blur(2px) hue-rotate(0.5turn)"),
            Some(vec![
                FilterFunction::Grayscale(0.5),
                FilterFunction::Blur(2.0),
                FilterFunction::HueRotate(180.0),
            ])
        );
        assert_eq!(
            parse("brightness(1.5)"),
            Some(vec![FilterFunction::Brightness(1.5)])
        );
        assert_eq!(parse("invert()"), Some(vec![FilterFunction::Invert(1.0)]));
        assert_eq!(parse("sepia(3)"), Some(vec![FilterFunction::Sepia(1.0)]));
    }

    #[test]
    fn parses_drop_shadow_in_either_order() {
        let red = css::parse_color("red").unwrap();
        let expected = FilterFunction::DropShadow {
            offset_x: 2.0,
            offset_y: 3.0,
            blur: 4.0,
            color: red,
        };
        assert_eq!(parse("drop-shadow(2px 3px 4px red)"), Some(vec![expected]));
        assert_eq!(parse("drop-shadow(red 2px 3px 4px)"), Some(vec![expected]));
    }

    #[test]
    fn none_is_empty_and_invalid_values_are_rejected() {
        assert_eq!(parse("none"), Some(Vec::new()));
        for invalid in [
            "url(#f)",
            "blur(-1px)",
            "blur(2)",
            "brightness(-1)",
            "grayscale(x)",
            "wobble(1)",
            "drop-shadow(1px)",
            "blur(1px",
        ] {
            assert_eq!(parse(invalid), None, "{invalid}");
        }
    }
}
