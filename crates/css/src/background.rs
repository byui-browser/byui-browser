//! The `background` shorthand (CSS Backgrounds 3 §2.10) and validation of
//! the background longhands the layout crate reads.

use crate::Declaration;
use crate::shorthands::CSS_WIDE_KEYWORDS;
use crate::values::{LengthContext, parse_calc_length_percentage, parse_length, parse_percentage};

/// The longhands `background` sets, with their initial values.
const LONGHANDS: [(&str, &str); 7] = [
    ("background-color", "transparent"),
    ("background-image", "none"),
    ("background-position", "0% 0%"),
    ("background-size", "auto"),
    ("background-repeat", "repeat"),
    ("background-origin", "padding-box"),
    ("background-clip", "border-box"),
];

/// Expands `background` into its color, image, position, size, repeat,
/// origin, and clip longhands, resetting the omitted ones. All but the color
/// get one comma-separated entry per layer. A layer's first `<box>` keyword
/// sets both its origin and clip; a second one sets the clip.
///
/// An invalid value expands to nothing, so the declaration is ignored: a
/// component that is not part of the grammar, a color outside the last
/// layer, two of the same component in a layer, or a position, size, or
/// repeat [`is_valid_longhand`] rejects.
///
/// Limitations: attachment components are accepted but dropped, and so is
/// the `text` clip keyword (the clip stays `border-box`). Images are only checked to be image functions here; an image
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
fn components(value: &str) -> Option<[String; 7]> {
    let layers = layers(value);
    let last = layers.len() - 1;
    let mut color = None;
    let mut lists: [Vec<String>; 4] = Default::default();
    let (mut origins, mut clips) = (Vec::new(), Vec::new());
    for (index, layer) in layers.into_iter().enumerate() {
        if layer.is_empty() {
            return None;
        }
        let [mut image, mut position, mut size, mut repeat]: [Vec<&str>; 4] = Default::default();
        let mut boxes: Vec<&str> = Vec::new();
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
            } else if matches!(lower.as_str(), "border-box" | "padding-box" | "content-box") {
                if boxes.len() == 2 {
                    return None;
                }
                boxes.push(token);
            } else if !matches!(lower.as_str(), "scroll" | "fixed" | "local" | "text") {
                return None;
            }
        }
        if slash && size.is_empty() {
            return None;
        }
        origins.push(
            boxes
                .first()
                .map_or(LONGHANDS[5].1, |origin| *origin)
                .to_owned(),
        );
        clips.push(boxes.last().map_or(LONGHANDS[6].1, |clip| *clip).to_owned());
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
    Some([
        color,
        image,
        position,
        size,
        repeat,
        origins.join(", "),
        clips.join(", "),
    ])
}

pub(crate) fn is_image(token: &str) -> bool {
    token == "none"
        || token.split_once('(').is_some_and(|(name, _)| {
            name.ends_with("gradient")
                || matches!(name, "url" | "image" | "image-set" | "cross-fade")
        })
}

pub(crate) fn is_position(token: &str) -> bool {
    matches!(token, "left" | "right" | "top" | "bottom" | "center") || length(token).is_some()
}

pub(crate) fn is_size(token: &str) -> bool {
    matches!(token, "auto" | "cover" | "contain") || length(token).is_some()
}

/// Splits `value` into comma-separated layers of white-space-separated
/// tokens. A `/` outside parentheses and quotes is a token of its own.
pub(crate) fn layers(value: &str) -> Vec<Vec<&str>> {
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
/// `background-position`, `background-size`, `background-repeat`,
/// `background-origin`, or `background-clip` (any other `property` is
/// valid).
///
/// This accepts what the layout crate's parsers for these properties accept
/// and nothing else, so that an unsupported value leaves an earlier
/// declaration in effect. The layout crate's background module mirrors these
/// rules; change both together.
///
/// Limitations: images are limited to `none`, `url()`, the linear, radial,
/// and conic gradient functions (and their `repeating-` forms) with the
/// layout crate's preludes, stops, and colors, and `image-set()` of those
/// (see [`image_set_choice`]); `cross-fade()` is not supported. `space` and `round` are accepted, though they draw as `repeat`.
pub(crate) fn is_valid_longhand(property: &str, value: &str) -> bool {
    let valid: fn(&[&str]) -> bool = match property {
        "background-image" => |tokens| matches!(tokens, [image] if valid_image(image)),
        "background-position" => valid_position,
        "background-size" => valid_size,
        "background-repeat" => valid_repeat,
        "background-origin" | "background-clip" => {
            |tokens| matches!(tokens, ["border-box" | "padding-box" | "content-box"])
        }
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
    if token == "none" {
        return true;
    }
    let Some((name, _)) = token.split_once('(') else {
        return false;
    };
    match name {
        "url" => function(token, "url").is_some(),
        "linear-gradient" | "repeating-linear-gradient" => function(token, name)
            .is_some_and(|arguments| valid_gradient(arguments, GradientKind::Linear)),
        "radial-gradient" | "repeating-radial-gradient" => function(token, name)
            .is_some_and(|arguments| valid_gradient(arguments, GradientKind::Radial)),
        "conic-gradient" | "repeating-conic-gradient" => function(token, name)
            .is_some_and(|arguments| valid_gradient(arguments, GradientKind::Conic)),
        "image-set" | "-webkit-image-set" => {
            image_set_choice(token).is_some_and(|(image, _)| valid_image(&image))
        }
        _ => false,
    }
}

/// The arguments of `text` when it is a call of the function `name`.
fn function<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let (called, rest) = text.split_once('(')?;
    let arguments = rest.strip_suffix(')')?;
    (called == name).then_some(arguments)
}

/// The image of the `image-set()` candidate to use, and its density in
/// image pixels per CSS pixel (`1x` is `1.0`).
///
/// `token` is one `image-set()` (or `-webkit-image-set()`) call, in any
/// letter case. The candidate with density `1x` is chosen, else the highest
/// density, since layout does not know the device pixel ratio. A candidate
/// without a resolution is `1x`. The returned image is the candidate's
/// `url()` or gradient, unchanged. Limitations: bare-string candidates
/// (`image-set("a.png" 1x)`), `type()` filtering, and `cross-fade()` are
/// not supported; a call with such a candidate, or none, returns `None`.
pub fn image_set_choice(token: &str) -> Option<(String, f32)> {
    let token = token.trim();
    let lower = token.to_ascii_lowercase();
    let open = lower.find('(')?;
    if !matches!(&lower[..open], "image-set" | "-webkit-image-set") {
        return None;
    }
    let arguments = token[open + 1..].strip_suffix(')')?;
    let mut candidates: Vec<(String, f32)> = Vec::new();
    for candidate in split(arguments, ',') {
        let parts = split(candidate, ' ');
        let (image, rest) = parts.split_first()?;
        if !image.contains('(') {
            return None;
        }
        let mut density = 1.0;
        for part in rest {
            let part = part.to_ascii_lowercase();
            if part.starts_with("type(") {
                continue;
            }
            let (number, scale) = if let Some(number) = part.strip_suffix("dppx") {
                (number, 1.0)
            } else if let Some(number) = part.strip_suffix("dpcm") {
                (number, 2.54 / 96.0)
            } else if let Some(number) = part.strip_suffix("dpi") {
                (number, 1.0 / 96.0)
            } else {
                (part.strip_suffix('x')?, 1.0)
            };
            let value = crate::values::parse_number(number)? * scale;
            if value <= 0.0 {
                return None;
            }
            density = value;
        }
        candidates.push(((*image).to_owned(), density));
    }
    candidates
        .iter()
        .find(|(_, density)| (density - 1.0).abs() < 1e-3)
        .or_else(|| {
            candidates
                .iter()
                .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
        })
        .cloned()
}

/// The kind of a gradient function, which decides its prelude and the
/// units of its stop positions.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GradientKind {
    Linear,
    Radial,
    Conic,
}

/// Whether `arguments` are `[<prelude>,]? <color-stop>, <color-stop>#`.
fn valid_gradient(arguments: &str, kind: GradientKind) -> bool {
    let mut parts = split(arguments, ',');
    let prelude = match kind {
        GradientKind::Linear => valid_direction(parts[0]),
        GradientKind::Radial => valid_radial_prelude(parts[0]),
        GradientKind::Conic => valid_conic_prelude(parts[0]),
    };
    if prelude {
        parts.remove(0);
    }
    let position = |token: &str| match kind {
        GradientKind::Conic => {
            (token.ends_with('%') && length(token).is_some()) || valid_angle(token)
        }
        _ => length(token).is_some(),
    };
    parts.len() >= 2
        && parts.iter().all(|part| {
            let color = |token: &str| {
                matches!(token, "currentcolor" | "transparent")
                    || crate::parse_color(token).is_some()
            };
            // The color may come before or after up to two positions.
            match split(part, ' ').as_slice() {
                [first, positions @ ..] if positions.len() <= 2 && color(first) => {
                    positions.iter().all(|token| position(token))
                }
                [positions @ .., last] if positions.len() <= 2 && color(last) => {
                    positions.iter().all(|token| position(token))
                }
                _ => false,
            }
        })
}

/// Whether `text` is a dimensioned `<angle>`.
fn valid_angle(text: &str) -> bool {
    ["deg", "grad", "rad", "turn"]
        .iter()
        .find_map(|unit| text.strip_suffix(unit))
        .is_some_and(|number| crate::values::parse_number(number).is_some())
}

/// Splits a gradient prelude at `at` into the part before it and the
/// position tokens after it.
fn split_at_position<'a>(tokens: &'a [&'a str]) -> (&'a [&'a str], Option<&'a [&'a str]>) {
    match tokens.iter().position(|token| *token == "at") {
        Some(at) => (&tokens[..at], Some(&tokens[at + 1..])),
        None => (tokens, None),
    }
}

/// Whether `text` is `[<shape> || <size>]? [at <position>]?` of a
/// `radial-gradient()`: a circle takes one length or a size keyword, an
/// ellipse two length-percentages or a size keyword.
fn valid_radial_prelude(text: &str) -> bool {
    let tokens = split(text, ' ');
    let (head, position) = split_at_position(&tokens);
    if position.is_some_and(|position| !valid_position(position)) {
        return false;
    }
    if head.is_empty() && position.is_none() {
        return false;
    }
    let (mut shape, mut keyword, mut lengths) = (None, false, Vec::new());
    for token in head {
        match *token {
            "circle" | "ellipse" if shape.is_none() => shape = Some(*token),
            "closest-side" | "farthest-side" | "closest-corner" | "farthest-corner"
                if !keyword && lengths.is_empty() =>
            {
                keyword = true;
            }
            _ if !keyword
                && length(token).is_some_and(|(px, percent)| px >= 0.0 && percent >= 0.0) =>
            {
                lengths.push(*token);
            }
            _ => return false,
        }
    }
    match lengths.as_slice() {
        [] => true,
        [one] => shape != Some("ellipse") && !one.ends_with('%'),
        [_, _] => shape != Some("circle"),
        _ => false,
    }
}

/// Whether `text` is `[from <angle>]? [at <position>]?` of a
/// `conic-gradient()`.
fn valid_conic_prelude(text: &str) -> bool {
    let tokens = split(text, ' ');
    let (head, position) = split_at_position(&tokens);
    if position.is_some_and(|position| !valid_position(position)) {
        return false;
    }
    match head {
        [] => position.is_some(),
        ["from", angle] => valid_angle(angle) || crate::values::parse_number(angle) == Some(0.0),
        _ => false,
    }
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

/// The URL inside a `url()` token, such as `url("a b.png")` or `url(a.png)`:
/// trimmed, with one pair of matching quotes removed. `None` when `token` is
/// not a `url()` call or its URL is empty.
///
/// This is how layout names a background image
/// (`layout::ImageKey::Src`), so an embedder that fetches background images
/// must key them by this text. CSS escapes inside the URL are not decoded.
pub fn url_argument(token: &str) -> Option<String> {
    let token = token.trim();
    let inner = token
        .get(..4)
        .filter(|name| name.eq_ignore_ascii_case("url("))
        .and_then(|_| token[4..].strip_suffix(')'))?
        .trim();
    let unquoted = ['"', '\'']
        .iter()
        .find_map(|quote| {
            inner
                .strip_prefix(*quote)
                .and_then(|rest| rest.strip_suffix(*quote))
        })
        .unwrap_or(inner);
    (!unquoted.is_empty()).then(|| unquoted.to_owned())
}

/// The URLs ([`url_argument`]) of the `url()` layers of a `background-image`
/// value, topmost layer first. Other layers (`none`, gradients) are skipped.
/// An `image-set()` layer contributes its chosen candidate
/// ([`image_set_choice`]) when that is a `url()`.
pub fn background_image_urls(value: &str) -> Vec<String> {
    split(value, ',')
        .into_iter()
        .filter_map(|layer| match image_set_choice(layer) {
            Some((image, _)) => url_argument(&image),
            None => url_argument(layer),
        })
        .collect()
}

/// Rewrites the URL of every `url()` in the style sheet `source` that
/// `resolve` maps to a new URL, leaving the rest of the text unchanged.
///
/// Embedders use this to make a style sheet's relative URLs absolute against
/// the style sheet's own URL before the sheet is cascaded with others, since
/// computed values no longer know which sheet they came from (CSS Values 4
/// §4.5.1). Comments and strings outside `url()` are skipped. A rewritten
/// URL is written quoted, with `"`, `\`, and line breaks percent-encoded.
pub fn rewrite_urls(source: &str, resolve: impl Fn(&str) -> Option<String>) -> String {
    let bytes = source.as_bytes();
    let is_name_byte =
        |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_') || byte >= 0x80;
    // The index just past the string that starts with a quote at `start`.
    let skip_string = |start: usize| {
        let quote = bytes[start];
        let mut index = start + 1;
        while index < bytes.len() && bytes[index] != quote {
            index += if bytes[index] == b'\\' { 2 } else { 1 };
        }
        (index + 1).min(bytes.len())
    };
    let mut output = String::with_capacity(source.len());
    let (mut index, mut copied) = (0, 0);
    while index < bytes.len() {
        match bytes[index] {
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                index = source[index + 2..]
                    .find("*/")
                    .map_or(bytes.len(), |end| index + 2 + end + 2);
            }
            b'"' | b'\'' => index = skip_string(index),
            b'(' if index >= 3
                && source
                    .get(index - 3..index)
                    .is_some_and(|name| name.eq_ignore_ascii_case("url"))
                && (index == 3 || !is_name_byte(bytes[index - 4])) =>
            {
                let start = index + 1;
                let mut end = start;
                while end < bytes.len() && bytes[end].is_ascii_whitespace() {
                    end += 1;
                }
                if matches!(bytes.get(end), Some(b'"' | b'\'')) {
                    end = skip_string(end);
                }
                let Some(close) = source[end..].find(')').map(|offset| end + offset) else {
                    break;
                };
                let resolved = url_argument(&format!("url({})", &source[start..close]))
                    .and_then(|url| resolve(&url));
                if let Some(resolved) = resolved {
                    output.push_str(&source[copied..start]);
                    output.push('"');
                    for character in resolved.chars() {
                        match character {
                            '"' => output.push_str("%22"),
                            '\\' => output.push_str("%5C"),
                            '\n' => output.push_str("%0A"),
                            '\r' => output.push_str("%0D"),
                            other => output.push(other),
                        }
                    }
                    output.push('"');
                    copied = close;
                }
                index = close + 1;
            }
            _ => index += 1,
        }
    }
    output.push_str(&source[copied..]);
    output
}

#[cfg(test)]
mod url_tests {
    use super::{background_image_urls, rewrite_urls, url_argument};

    #[test]
    fn url_arguments_are_trimmed_and_unquoted() {
        assert_eq!(url_argument("url( a.png )").as_deref(), Some("a.png"));
        assert_eq!(url_argument("URL('a b.png')").as_deref(), Some("a b.png"));
        assert_eq!(url_argument("url(\"x\")").as_deref(), Some("x"));
        assert_eq!(url_argument("url()"), None);
        assert_eq!(url_argument("linear-gradient(red, blue)"), None);
    }

    #[test]
    fn background_image_urls_skip_other_layers() {
        assert_eq!(
            background_image_urls("url(\"a,b.png\"), none, linear-gradient(red, blue), url(c)"),
            ["a,b.png", "c"]
        );
    }

    #[test]
    fn rewriting_resolves_urls_but_not_strings_comments_or_other_functions() {
        let source = ".a{background:url(/images/s.png) 0 -261px repeat-x}\
            /* url(comment.png) */.b{content:\"url(string.png)\";background-image:URL( 'q.png' )}\
            .c{background:myurl(x.png)}.d{background:url(data:image/png;base64,AA)}";
        let rewritten = rewrite_urls(source, |url| {
            (!url.starts_with("data:")).then(|| format!("https://example.com/{url}"))
        });
        assert_eq!(
            rewritten,
            ".a{background:url(\"https://example.com//images/s.png\") 0 -261px repeat-x}\
            /* url(comment.png) */.b{content:\"url(string.png)\";\
            background-image:URL(\"https://example.com/q.png\")}\
            .c{background:myurl(x.png)}.d{background:url(data:image/png;base64,AA)}"
        );
        assert_eq!(
            rewrite_urls("a{b:url(\"x\\\"y\")}", |_| Some("q\"r".into())),
            "a{b:url(\"q%22r\")}"
        );
    }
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
        assert_eq!(
            values("red"),
            [
                "red",
                "none",
                "0% 0%",
                "auto",
                "repeat",
                "padding-box",
                "border-box"
            ]
        );
        assert_eq!(
            values("none"),
            [
                "transparent",
                "none",
                "0% 0%",
                "auto",
                "repeat",
                "padding-box",
                "border-box"
            ]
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
                "no-repeat",
                "padding-box",
                "border-box"
            ]
        );
        assert_eq!(
            values("center / cover url(a.png) content-box padding-box"),
            [
                "transparent",
                "url(a.png)",
                "center",
                "cover",
                "repeat",
                "content-box",
                "padding-box"
            ]
        );
        assert_eq!(values("url(a.png) border-box")[5..], ["border-box"; 2]);
        assert_eq!(
            values("calc(100% - 10px) 0 / calc(50% + 2px) CanvasText"),
            [
                "CanvasText",
                "none",
                "calc(100% - 10px) 0",
                "calc(50% + 2px)",
                "repeat",
                "padding-box",
                "border-box"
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
                "repeat, repeat-x, repeat",
                "padding-box, padding-box, padding-box",
                "border-box, border-box, border-box"
            ]
        );
    }

    #[test]
    fn css_wide_keywords_are_copied_to_every_longhand() {
        assert_eq!(values("Inherit"), ["Inherit"; 7]);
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
            "url(a) border-box padding-box content-box",
        ] {
            assert!(expand(value).is_empty(), "{value}");
        }
    }

    #[test]
    fn image_sets_pick_one_x_then_the_highest_density() {
        let choice = |text: &str| crate::image_set_choice(text);
        assert_eq!(
            choice("image-set(url(a.png) 2x, url(b.png) 1x)"),
            Some(("url(b.png)".to_owned(), 1.0))
        );
        assert_eq!(
            choice("IMAGE-SET(url(a.png) 2x, url(b.png) 3x)"),
            Some(("url(b.png)".to_owned(), 3.0))
        );
        assert_eq!(
            choice("-webkit-image-set(url(a.png))"),
            Some(("url(a.png)".to_owned(), 1.0))
        );
        assert_eq!(
            choice("image-set(url(a.png) 96dpi)").map(|c| c.1),
            Some(1.0)
        );
        assert_eq!(choice("url(a.png)"), None);
        assert_eq!(
            crate::background_image_urls("image-set(url(a.png) 1x, url(b.png) 2x), url(c.png)"),
            ["a.png", "c.png"]
        );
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
                    "radial-gradient(red, blue)",
                    "radial-gradient(circle closest-side at 10px 20%, red, blue 50%)",
                    "radial-gradient(10px 20px, red, blue)",
                    "repeating-radial-gradient(circle 5px, red, blue 10px)",
                    "conic-gradient(red, blue)",
                    "conic-gradient(from 45deg at center, red 10%, blue 0.5turn)",
                    "repeating-linear-gradient(45deg, red 0 10px, blue 10px 20px)",
                    "image-set(url(a.png) 1x, url(b.png) 2x)",
                    "image-set(linear-gradient(red, blue) 1x)",
                ][..],
                &[
                    "linear-gradient(red)",
                    "linear-gradient(to middle, red, blue)",
                    "linear-gradient(10, red, blue)",
                    "linear-gradient(red 1px 2px 3px, blue)",
                    "linear-gradient(red, 50%, blue)",
                    "radial-gradient(circle 10px 20px, red, blue)",
                    "radial-gradient(ellipse 10px, red, blue)",
                    "conic-gradient(red 10px, blue)",
                    "conic-gradient(from 10px, red, blue)",
                    "cross-fade(url(a.png), url(b.png), 50%)",
                    "image-set(\"a.png\" 1x)",
                    "image-set()",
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
