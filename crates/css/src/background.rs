//! The `background` shorthand (CSS Backgrounds 3 §2.10) and validation of
//! the background longhands the layout crate reads.

use crate::Declaration;
use crate::shorthands::CSS_WIDE_KEYWORDS;
use crate::values::{LengthContext, parse_calc_length_percentage, parse_length, parse_percentage};

/// The longhands `background` sets, with their initial values.
const LONGHANDS: [(&str, &str); 5] = [
    ("background-color", "transparent"),
    ("background-image", "none"),
    ("background-position", "0% 0%"),
    ("background-size", "auto"),
    ("background-repeat", "repeat"),
];

/// Expands `background` into its color, image, position, size, and repeat
/// longhands, resetting the omitted ones. All but the color get one
/// comma-separated entry per layer.
///
/// An invalid value expands to nothing, so the declaration is ignored: a
/// component that is not part of the grammar, a color outside the last
/// layer, two of the same component in a layer, or a position, size, or
/// repeat [`is_valid_longhand`] rejects.
///
/// Limitations: attachment, origin, and clip components are accepted but
/// dropped. Images are only checked to be image functions here; an image
/// the layout crate cannot draw, such as `radial-gradient()`, is dropped
/// with its longhand when the expanded declarations are validated, and the
/// other longhands still apply. Components of one kind need not be adjacent.
pub(crate) fn expand(value: &str) -> Vec<Declaration> {
    let value = value.trim();
    let wide = CSS_WIDE_KEYWORDS
        .iter()
        .any(|keyword| value.eq_ignore_ascii_case(keyword));
    let values = if wide {
        std::array::from_fn(|_| value.to_owned())
    } else if let Some(values) = components(value) {
        values
    } else {
        log::debug!("ignoring invalid background value {value:?}");
        return Vec::new();
    };
    LONGHANDS
        .iter()
        .zip(values)
        .map(|((property, _), value)| Declaration {
            property: (*property).to_owned(),
            value,
        })
        .collect()
}

/// The value of each of [`LONGHANDS`] in a list of layers, or `None` when
/// the list is invalid.
fn components(value: &str) -> Option<[String; 5]> {
    let layers = layers(value);
    let last = layers.len() - 1;
    let mut color = None;
    let mut lists: [Vec<String>; 4] = Default::default();
    for (index, layer) in layers.into_iter().enumerate() {
        if layer.is_empty() {
            return None;
        }
        let [mut image, mut position, mut size, mut repeat]: [Vec<&str>; 4] = Default::default();
        let (mut slash, mut in_size) = (false, false);
        for token in layer {
            let lower = token.to_ascii_lowercase();
            if token == "/" {
                // `<position> / <size>`.
                if slash || position.is_empty() {
                    return None;
                }
                (slash, in_size) = (true, true);
                continue;
            }
            in_size = in_size && size.len() < 2 && is_size(&lower);
            if in_size {
                size.push(token);
            } else if crate::validate::valid_color(&lower) {
                if index != last || color.is_some() {
                    return None;
                }
                color = Some(token);
            } else if is_image(&lower) {
                if !image.is_empty() {
                    return None;
                }
                image.push(token);
            } else if is_position(&lower) {
                position.push(token);
            } else if matches!(
                lower.as_str(),
                "repeat" | "no-repeat" | "repeat-x" | "repeat-y" | "space" | "round"
            ) {
                repeat.push(token);
            } else if !matches!(
                lower.as_str(),
                "scroll"
                    | "fixed"
                    | "local"
                    | "border-box"
                    | "padding-box"
                    | "content-box"
                    | "text"
            ) {
                return None;
            }
        }
        if slash && size.is_empty() {
            return None;
        }
        let parts = [image, position, size, repeat];
        for ((list, part), (property, initial)) in lists.iter_mut().zip(parts).zip(&LONGHANDS[1..])
        {
            if part.is_empty() {
                list.push((*initial).to_owned());
                continue;
            }
            let part = part.join(" ");
            let lower = part.to_ascii_lowercase();
            if *property != "background-image" && !is_valid_longhand(property, &lower) {
                return None;
            }
            list.push(part);
        }
    }
    let [image, position, size, repeat] = lists.map(|list| list.join(", "));
    let color = color.unwrap_or(LONGHANDS[0].1).to_owned();
    Some([color, image, position, size, repeat])
}

fn is_image(token: &str) -> bool {
    token == "none"
        || token.split_once('(').is_some_and(|(name, _)| {
            name.ends_with("gradient")
                || matches!(name, "url" | "image" | "image-set" | "cross-fade")
        })
}

fn is_position(token: &str) -> bool {
    matches!(token, "left" | "right" | "top" | "bottom" | "center") || length(token).is_some()
}

fn is_size(token: &str) -> bool {
    matches!(token, "auto" | "cover" | "contain") || length(token).is_some()
}

/// Splits `value` into comma-separated layers of white-space-separated
/// tokens. A `/` outside parentheses and quotes is a token of its own.
fn layers(value: &str) -> Vec<Vec<&str>> {
    let mut layers = Vec::new();
    let mut layer = Vec::new();
    let mut depth = 0_usize;
    let mut quote = None;
    let mut start = 0;
    for (index, character) in value.char_indices() {
        match (quote, character) {
            (Some(open), _) if open == character => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(character),
            (None, '(') => depth += 1,
            (None, ')') => depth = depth.saturating_sub(1),
            _ if depth == 0
                && (matches!(character, ',' | '/') || character.is_ascii_whitespace()) =>
            {
                let end = index + character.len_utf8();
                if start < index {
                    layer.push(&value[start..index]);
                }
                match character {
                    '/' => layer.push(&value[index..end]),
                    ',' => layers.push(std::mem::take(&mut layer)),
                    _ => {}
                }
                start = end;
            }
            _ => {}
        }
    }
    if start < value.len() {
        layer.push(&value[start..]);
    }
    layers.push(layer);
    layers
}

/// Whether lowercase `value` is a valid `background-image`,
/// `background-position`, `background-size`, or `background-repeat` (any
/// other `property` is valid).
///
/// This accepts what the layout crate's parsers for these properties accept
/// and nothing else, so that an unsupported value leaves an earlier
/// declaration in effect. The layout crate's background module mirrors these
/// rules; change both together.
///
/// Limitations: images are limited to `none`, `url()`, and
/// `linear-gradient()` with the layout crate's directions, stops, and
/// colors. `space` and `round` are accepted, though they draw as `repeat`.
pub(crate) fn is_valid_longhand(property: &str, value: &str) -> bool {
    let valid: fn(&[&str]) -> bool = match property {
        "background-image" => |tokens| matches!(tokens, [image] if valid_image(image)),
        "background-position" => valid_position,
        "background-size" => valid_size,
        "background-repeat" => valid_repeat,
        _ => return true,
    };
    split(value, ',')
        .into_iter()
        .all(|layer| valid(&split(layer, ' ')))
}

/// Lengths are converted only to check that they parse; any context will do.
const CHECK_CONTEXT: LengthContext = LengthContext {
    font_size: 16.0,
    root_font_size: 16.0,
    viewport_width: 0.0,
    viewport_height: 0.0,
};

/// The `(px, percent)` of a lowercase `<length-percentage>`: a length, a
/// percentage, or a `calc()`, `min()`, `max()`, or `clamp()` that reduces to
/// a percentage plus a length. Only the signs of plain values are meaningful.
fn length(token: &str) -> Option<(f32, f32)> {
    if !token.contains('(') {
        return parse_percentage(token)
            .map(|percent| (0.0, percent))
            .or_else(|| parse_length(token).map(|length| (length.value, 0.0)));
    }
    parse_calc_length_percentage(token, &CHECK_CONTEXT)
}

fn valid_position(tokens: &[&str]) -> bool {
    let x = |token: &str| matches!(token, "left" | "right" | "center");
    let y = |token: &str| matches!(token, "top" | "bottom" | "center");
    let offset = |token: &str| length(token).is_some();
    match tokens {
        [one] => x(one) || y(one) || offset(one),
        [first, second] => {
            (y(first) && x(second))
                || ((x(first) || offset(first)) && (y(second) || offset(second)))
        }
        [_, _, _] | [_, _, _, _] => {
            // Two keywords, each but `center` optionally followed by an
            // offset from that edge.
            let mut sides: Vec<(&str, bool)> = Vec::new();
            for token in tokens {
                if offset(token) {
                    match sides.last_mut() {
                        Some((side, offset)) if !*offset && *side != "center" => *offset = true,
                        _ => return false,
                    }
                } else {
                    sides.push((token, false));
                }
            }
            let edge = |(side, _): &(&str, bool), axis: &dyn Fn(&str) -> bool| axis(side);
            matches!(sides.as_slice(), [first, second]
                if (edge(first, &x) && edge(second, &y)) || (edge(first, &y) && edge(second, &x)))
        }
        _ => false,
    }
}

fn valid_size(tokens: &[&str]) -> bool {
    // Negative literals are invalid; a `calc()` is clamped when used.
    let size = |token: &str| {
        token == "auto"
            || length(token)
                .is_some_and(|(px, percent)| token.contains('(') || (px >= 0.0 && percent >= 0.0))
    };
    match tokens {
        ["cover" | "contain"] => true,
        [width] => size(width),
        [width, height] => size(width) && size(height),
        _ => false,
    }
}

fn valid_repeat(tokens: &[&str]) -> bool {
    let axis = |token: &str| matches!(token, "repeat" | "no-repeat" | "space" | "round");
    match tokens {
        ["repeat-x" | "repeat-y"] => true,
        [both] => axis(both),
        [x, y] => axis(x) && axis(y),
        _ => false,
    }
}

fn valid_image(token: &str) -> bool {
    token == "none"
        || function(token, "url").is_some()
        || function(token, "linear-gradient").is_some_and(valid_gradient)
}

/// The arguments of `text` when it is a call of the function `name`.
fn function<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let (called, rest) = text.split_once('(')?;
    let arguments = rest.strip_suffix(')')?;
    (called == name).then_some(arguments)
}

/// Whether `arguments` are `[<direction>,]? <color-stop>, <color-stop>#`.
fn valid_gradient(arguments: &str) -> bool {
    let mut parts = split(arguments, ',');
    if valid_direction(parts[0]) {
        parts.remove(0);
    }
    parts.len() >= 2
        && parts.iter().all(|part| {
            let color = |token: &str| {
                matches!(token, "currentcolor" | "transparent")
                    || crate::parse_color(token).is_some()
            };
            // The color may come before or after up to two positions.
            match split(part, ' ').as_slice() {
                [first, positions @ ..] if positions.len() <= 2 && color(first) => {
                    positions.iter().all(|position| length(position).is_some())
                }
                [positions @ .., last] if positions.len() <= 2 && color(last) => {
                    positions.iter().all(|position| length(position).is_some())
                }
                _ => false,
            }
        })
}

/// Whether `text` is an `<angle>`, the legacy unitless zero, or
/// `to <side-or-corner>`.
fn valid_direction(text: &str) -> bool {
    let horizontal = |side: &str| matches!(side, "left" | "right");
    let vertical = |side: &str| matches!(side, "top" | "bottom");
    if let ["to", sides @ ..] = split(text, ' ').as_slice() {
        return match sides {
            [side] => horizontal(side) || vertical(side),
            [a, b] => (horizontal(a) && vertical(b)) || (vertical(a) && horizontal(b)),
            _ => false,
        };
    }
    let number = ["deg", "grad", "rad", "turn"]
        .iter()
        .find_map(|unit| text.strip_suffix(unit));
    match number {
        Some(number) => crate::values::parse_number(number).is_some(),
        None => crate::values::parse_number(text) == Some(0.0),
    }
}

/// Splits `text` on `separator` outside parentheses and quotes, the same way
/// the layout crate's background parsers do. A space separator splits on
/// runs of white space; a comma keeps empty parts, which no validator
/// accepts.
fn split(text: &str, separator: char) -> Vec<&str> {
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
    use super::{LONGHANDS, expand, is_valid_longhand};

    fn values(value: &str) -> Vec<String> {
        let declarations = expand(value);
        assert!(
            declarations
                .iter()
                .map(|declaration| declaration.property.as_str())
                .eq(LONGHANDS.iter().map(|(property, _)| *property)),
            "{value}"
        );
        declarations
            .into_iter()
            .map(|declaration| declaration.value)
            .collect()
    }

    #[test]
    fn a_color_resets_every_other_longhand() {
        assert_eq!(values("red"), ["red", "none", "0% 0%", "auto", "repeat"]);
        assert_eq!(
            values("none"),
            ["transparent", "none", "0% 0%", "auto", "repeat"]
        );
    }

    #[test]
    fn every_component_reaches_its_longhand() {
        assert_eq!(
            values("no-repeat right 10px/50% auto linear-gradient(to left, red, blue) fixed #00f"),
            [
                "#00f",
                "linear-gradient(to left, red, blue)",
                "right 10px",
                "50% auto",
                "no-repeat"
            ]
        );
        assert_eq!(
            values("center / cover url(a.png) padding-box content-box"),
            ["transparent", "url(a.png)", "center", "cover", "repeat"]
        );
        assert_eq!(
            values("calc(100% - 10px) 0 / calc(50% + 2px) CanvasText"),
            [
                "CanvasText",
                "none",
                "calc(100% - 10px) 0",
                "calc(50% + 2px)",
                "repeat"
            ]
        );
    }

    #[test]
    fn layers_become_comma_separated_lists() {
        assert_eq!(
            values(
                "url(\"a,b/c.png\") left top,linear-gradient(red, blue) 0 0/10px repeat-x, \
                 rgb(1 2 3 / 50%)"
            ),
            [
                "rgb(1 2 3 / 50%)",
                "url(\"a,b/c.png\"), linear-gradient(red, blue), none",
                "left top, 0 0, 0% 0%",
                "auto, 10px, auto",
                "repeat, repeat-x, repeat"
            ]
        );
    }

    #[test]
    fn css_wide_keywords_are_copied_to_every_longhand() {
        assert_eq!(values("Inherit"), ["Inherit"; 5]);
    }

    #[test]
    fn invalid_values_expand_to_nothing() {
        for value in [
            "url(x) bogus",
            "red, url(x)",
            "red blue",
            "url(a) url(b)",
            "/ 10px red",
            "0 0 / red",
            "top 5px red",
            "red,",
            "0 0 / -5px",
            "repeat-x repeat",
            "inherit red",
        ] {
            assert!(expand(value).is_empty(), "{value}");
        }
    }

    #[test]
    fn longhands_accept_what_layout_draws() {
        for (property, valid, invalid) in [
            (
                "background-image",
                &[
                    "none",
                    "url(a.png), none",
                    "linear-gradient(red, blue)",
                    "linear-gradient(to top left, red 10%, currentcolor 20px 30%, blue)",
                    "linear-gradient(0.25turn, 10% red, calc(50% - 2px) blue)",
                    "linear-gradient(0, transparent, red)",
                ][..],
                &[
                    "linear-gradient(red)",
                    "linear-gradient(to middle, red, blue)",
                    "linear-gradient(10, red, blue)",
                    "linear-gradient(red 1px 2px 3px, blue)",
                    "linear-gradient(red, 50%, blue)",
                    "radial-gradient(red, blue)",
                    "none,",
                    "image",
                ][..],
            ),
            (
                "background-position",
                &[
                    "0 0",
                    "center",
                    "bottom",
                    "center left",
                    "right 5px bottom 10%",
                    "center top 5px",
                    "calc(100% - 10px) 0",
                    "left, 5px 1em",
                ],
                &[
                    "top 5px",
                    "5px left",
                    "left right",
                    "center 5px top",
                    "left 1px right 2px",
                    "1px 2px 3px",
                    "calc(5)",
                    "banana",
                ],
            ),
            (
                "background-size",
                &["auto", "cover", "10px", "auto 50%", "calc(50% - 20px) 0"],
                &["-1px", "10px cover", "1px 2px 3px", "contain contain"],
            ),
            (
                "background-repeat",
                &[
                    "repeat",
                    "repeat-x, no-repeat",
                    "space round",
                    "no-repeat repeat",
                ],
                &["repeat-x repeat", "repeat repeat repeat", "banana"],
            ),
        ] {
            for value in valid {
                assert!(is_valid_longhand(property, value), "{property}: {value}");
            }
            for value in invalid {
                assert!(!is_valid_longhand(property, value), "{property}: {value}");
            }
        }
    }
}
