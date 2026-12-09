//! `color-mix()` and the CSS Color 4 functional color notations.

use crate::color::{CssColor, parse_color_with};

/// A color interpolation space understood by `color-mix()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Space {
    Srgb,
    SrgbLinear,
    Oklab,
    Oklch,
    Lab,
    Lch,
    Hsl,
    Hwb,
}

impl Space {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "srgb" => Self::Srgb,
            "srgb-linear" => Self::SrgbLinear,
            "oklab" => Self::Oklab,
            "oklch" => Self::Oklch,
            "lab" => Self::Lab,
            "lch" => Self::Lch,
            "hsl" => Self::Hsl,
            "hwb" => Self::Hwb,
            _ => return None,
        })
    }

    /// Index of the hue component for polar spaces.
    fn hue_index(self) -> Option<usize> {
        match self {
            Self::Oklch | Self::Lch => Some(2),
            Self::Hsl | Self::Hwb => Some(0),
            _ => None,
        }
    }
}

fn to_linear(c: f64) -> f64 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn from_linear(c: f64) -> f64 {
    if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.max(0.0).powf(1.0 / 2.4) - 0.055
    }
}

fn mul(m: [[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|i| m[i][0] * v[0] + m[i][1] * v[1] + m[i][2] * v[2])
}

const LINEAR_TO_XYZ_D50: [[f64; 3]; 3] = [
    [0.4360747, 0.3850649, 0.1430804],
    [0.2225045, 0.7168786, 0.0606169],
    [0.0139322, 0.0971045, 0.7141733],
];
const XYZ_D50_TO_LINEAR: [[f64; 3]; 3] = [
    [3.1338561, -1.6168667, -0.4906146],
    [-0.9787684, 1.9161415, 0.0334540],
    [0.0719453, -0.2289914, 1.4052427],
];
const D50: [f64; 3] = [0.3457 / 0.3585, 1.0, (1.0 - 0.3457 - 0.3585) / 0.3585];

fn rgb_to_lab(rgb: [f64; 3]) -> [f64; 3] {
    let xyz = mul(LINEAR_TO_XYZ_D50, rgb.map(to_linear));
    let f = |t: f64| {
        if t > 216.0 / 24389.0 {
            t.cbrt()
        } else {
            (24389.0 / 27.0 * t + 16.0) / 116.0
        }
    };
    let [fx, fy, fz] = [0, 1, 2].map(|i| f(xyz[i] / D50[i]));
    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

fn lab_to_rgb(lab: [f64; 3]) -> [f64; 3] {
    let fy = (lab[0] + 16.0) / 116.0;
    let fx = lab[1] / 500.0 + fy;
    let fz = fy - lab[2] / 200.0;
    let inverse = |t: f64| {
        if t.powi(3) > 216.0 / 24389.0 {
            t.powi(3)
        } else {
            (116.0 * t - 16.0) / (24389.0 / 27.0)
        }
    };
    let xyz = [fx, fy, fz].map(inverse);
    let xyz = [0, 1, 2].map(|i| xyz[i] * D50[i]);
    mul(XYZ_D50_TO_LINEAR, xyz).map(from_linear)
}

fn rgb_to_oklab(rgb: [f64; 3]) -> [f64; 3] {
    let [r, g, b] = rgb.map(to_linear);
    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
    [
        0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s,
        1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s,
        0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s,
    ]
}

fn oklab_to_rgb(lab: [f64; 3]) -> [f64; 3] {
    let l = (lab[0] + 0.3963377774 * lab[1] + 0.2158037573 * lab[2]).powi(3);
    let m = (lab[0] - 0.1055613458 * lab[1] - 0.0638541728 * lab[2]).powi(3);
    let s = (lab[0] - 0.0894841775 * lab[1] - 1.2914855480 * lab[2]).powi(3);
    [
        4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
        -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
        -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s,
    ]
    .map(from_linear)
}

fn rgb_to_hsl(rgb: [f64; 3]) -> [f64; 3] {
    let [r, g, b] = rgb;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    let d = max - min;
    if d.abs() < 1e-12 {
        return [0.0, 0.0, l];
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs());
    let h = if max == r {
        ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    } * 60.0;
    [h, s, l]
}

fn hsl_to_rgb(hsl: [f64; 3]) -> [f64; 3] {
    let [h, s, l] = [hsl[0].rem_euclid(360.0), hsl[1].clamp(0.0, 1.0), hsl[2]];
    let a = s * l.min(1.0 - l);
    let f = |n: f64| {
        let k = (n + h / 30.0) % 12.0;
        l - a * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)
    };
    [f(0.0), f(8.0), f(4.0)]
}

fn rgb_to_hwb(rgb: [f64; 3]) -> [f64; 3] {
    let hsl = rgb_to_hsl(rgb);
    let white = rgb[0].min(rgb[1]).min(rgb[2]);
    let black = 1.0 - rgb[0].max(rgb[1]).max(rgb[2]);
    [hsl[0], white, black]
}

fn hwb_to_rgb(hwb: [f64; 3]) -> [f64; 3] {
    let [h, w, b] = hwb;
    let (w, b) = (w.max(0.0), b.max(0.0));
    if w + b >= 1.0 {
        return [w / (w + b); 3];
    }
    hsl_to_rgb([h, 1.0, 0.5]).map(|c| c * (1.0 - w - b) + w)
}

fn polar(lab: [f64; 3]) -> [f64; 3] {
    let chroma = lab[1].hypot(lab[2]);
    let hue = if chroma < 1e-9 {
        0.0
    } else {
        lab[2].atan2(lab[1]).to_degrees().rem_euclid(360.0)
    };
    [lab[0], chroma, hue]
}

fn rectangular(lch: [f64; 3]) -> [f64; 3] {
    let radians = lch[2].to_radians();
    [lch[0], lch[1] * radians.cos(), lch[1] * radians.sin()]
}

/// Converts gamma-encoded sRGB (0 to 1) into `space`'s components.
fn rgb_to_space(rgb: [f64; 3], space: Space) -> [f64; 3] {
    match space {
        Space::Srgb => rgb,
        Space::SrgbLinear => rgb.map(to_linear),
        Space::Oklab => rgb_to_oklab(rgb),
        Space::Oklch => polar(rgb_to_oklab(rgb)),
        Space::Lab => rgb_to_lab(rgb),
        Space::Lch => polar(rgb_to_lab(rgb)),
        Space::Hsl => rgb_to_hsl(rgb),
        Space::Hwb => rgb_to_hwb(rgb),
    }
}

fn space_to_rgb(value: [f64; 3], space: Space) -> [f64; 3] {
    match space {
        Space::Srgb => value,
        Space::SrgbLinear => value.map(from_linear),
        Space::Oklab => oklab_to_rgb(value),
        Space::Oklch => oklab_to_rgb(rectangular(value)),
        Space::Lab => lab_to_rgb(value),
        Space::Lch => lab_to_rgb(rectangular(value)),
        Space::Hsl => hsl_to_rgb(value),
        Space::Hwb => hwb_to_rgb(value),
    }
}

/// Hue interpolation strategy of `color-mix()`.
#[derive(Clone, Copy, PartialEq)]
enum HueMethod {
    Shorter,
    Longer,
    Increasing,
    Decreasing,
}

fn to_unit(c: u8) -> f64 {
    f64::from(c) / 255.0
}

fn to_byte(c: f64) -> u8 {
    (c.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Parses a color-mix operand into (color, optional percentage).
fn mix_operand(text: &str, current: Option<&str>) -> Option<(CssColor, Option<f64>)> {
    let text = text.trim();
    // The percentage may come before or after the color.
    let percent_of = |word: &str| word.strip_suffix('%')?.parse::<f64>().ok();
    let (color_text, percent) = if let Some((head, tail)) = text.rsplit_once(char::is_whitespace)
        && let Some(percent) = percent_of(tail)
    {
        (head, Some(percent))
    } else if let Some((head, tail)) = text.split_once(char::is_whitespace)
        && let Some(percent) = percent_of(head)
    {
        (tail, Some(percent))
    } else {
        (text, None)
    };
    if percent.is_some_and(|percent| !(0.0..=100.0).contains(&percent)) {
        return None;
    }
    let color_text = color_text.trim();
    let color = if color_text.eq_ignore_ascii_case("transparent") {
        CssColor {
            r: 0,
            g: 0,
            b: 0,
            a: 0,
        }
    } else if color_text.eq_ignore_ascii_case("currentcolor") {
        parse_color_with(current?, None)?
    } else {
        parse_color_with(color_text, current)?
    };
    Some((color, percent))
}

/// Splits `text` at top-level commas.
fn split_top_level(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut depth, mut start) = (0usize, 0);
    for (index, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(&text[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(&text[start..]);
    parts
}

/// Evaluates the arguments of `color-mix(...)` (CSS Color 5 §3).
pub(crate) fn mix_colors(args: &str, current: Option<&str>) -> Option<CssColor> {
    let parts = split_top_level(args);
    let [head, first, second] = parts.as_slice() else {
        return None;
    };
    let mut words = head.split_ascii_whitespace();
    if words.next()? != "in" {
        return None;
    }
    let space = Space::parse(words.next()?)?;
    let mut method = HueMethod::Shorter;
    if let Some(word) = words.next() {
        if space.hue_index().is_none() || words.next()? != "hue" || words.next().is_some() {
            return None;
        }
        method = match word {
            "shorter" => HueMethod::Shorter,
            "longer" => HueMethod::Longer,
            "increasing" => HueMethod::Increasing,
            "decreasing" => HueMethod::Decreasing,
            _ => return None,
        };
    }
    let (c1, p1) = mix_operand(first, current)?;
    let (c2, p2) = mix_operand(second, current)?;
    let (p1, p2) = match (p1, p2) {
        (None, None) => (50.0, 50.0),
        (Some(a), None) => (a, 100.0 - a),
        (None, Some(b)) => (100.0 - b, b),
        (Some(a), Some(b)) => (a, b),
    };
    let sum = p1 + p2;
    if sum <= 0.0 {
        return None;
    }
    let alpha_multiplier = if sum < 100.0 { sum / 100.0 } else { 1.0 };
    let (p1, p2) = (p1 / sum, p2 / sum);

    let (a1, a2) = (to_unit(c1.a), to_unit(c2.a));
    let mut s1 = rgb_to_space([to_unit(c1.r), to_unit(c1.g), to_unit(c1.b)], space);
    let mut s2 = rgb_to_space([to_unit(c2.r), to_unit(c2.g), to_unit(c2.b)], space);
    let hue = space.hue_index();
    if let Some(h) = hue {
        // Achromatic colors take the other color's hue.
        let achromatic = |value: [f64; 3]| match space {
            Space::Hwb => value[1] + value[2] >= 1.0 - 1e-6,
            _ => value[1] < 1e-6,
        };
        match (achromatic(s1), achromatic(s2)) {
            (true, false) => s1[h] = s2[h],
            (false, true) => s2[h] = s1[h],
            _ => {}
        }
        let (mut h1, mut h2) = (s1[h].rem_euclid(360.0), s2[h].rem_euclid(360.0));
        let diff = h2 - h1;
        match method {
            HueMethod::Shorter if diff > 180.0 => h1 += 360.0,
            HueMethod::Shorter if diff < -180.0 => h2 += 360.0,
            HueMethod::Longer if diff > 0.0 && diff < 180.0 => h1 += 360.0,
            HueMethod::Longer if diff > -180.0 && diff <= 0.0 => h2 += 360.0,
            HueMethod::Increasing if diff < 0.0 => h2 += 360.0,
            HueMethod::Decreasing if diff > 0.0 => h1 += 360.0,
            _ => {}
        }
        s1[h] = h1;
        s2[h] = h2;
    }
    let alpha = a1 * p1 + a2 * p2;
    let mut mixed = [0.0; 3];
    for (i, slot) in mixed.iter_mut().enumerate() {
        *slot = if Some(i) == hue {
            s1[i] * p1 + s2[i] * p2
        } else if alpha > 0.0 {
            // Premultiplied interpolation (CSS Color 4 §12.3).
            (s1[i] * a1 * p1 + s2[i] * a2 * p2) / alpha
        } else {
            0.0
        };
    }
    let rgb = space_to_rgb(mixed, space);
    Some(CssColor {
        r: to_byte(rgb[0]),
        g: to_byte(rgb[1]),
        b: to_byte(rgb[2]),
        a: to_byte(alpha * alpha_multiplier),
    })
}

/// Parses an angle (`deg`, `rad`, `grad`, `turn`, or a bare number) to degrees.
fn parse_hue(text: &str) -> Option<f64> {
    if text == "none" {
        return Some(0.0);
    }
    let (number, scale) = if let Some(n) = text.strip_suffix("deg") {
        (n, 1.0)
    } else if let Some(n) = text.strip_suffix("grad") {
        (n, 0.9)
    } else if let Some(n) = text.strip_suffix("rad") {
        (n, 180.0 / std::f64::consts::PI)
    } else if let Some(n) = text.strip_suffix("turn") {
        (n, 360.0)
    } else {
        (text, 1.0)
    };
    number
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .map(|v| v * scale)
}

/// Parses a number or percentage; a percentage maps 100% to `percent_scale`.
fn parse_component(text: &str, percent_scale: f64) -> Option<f64> {
    if text == "none" {
        return Some(0.0);
    }
    let value = match text.strip_suffix('%') {
        Some(n) => n.parse::<f64>().ok()? / 100.0 * percent_scale,
        None => text.parse::<f64>().ok()?,
    };
    value.is_finite().then_some(value)
}

/// A percentage-valued `hsl()`/`hwb()` component as a 0 to 1 fraction.
fn parse_fraction(text: &str) -> Option<f64> {
    let value = parse_component(text, 1.0)?;
    Some(if text.ends_with('%') {
        value
    } else {
        value / 100.0
    })
}

/// Parses the arguments of `hsl()`, `hwb()`, `lab()`, `lch()`, `oklab()`,
/// and `oklch()` into sRGB.
pub(crate) fn parse_color_function(name: &str, args: &str) -> Option<CssColor> {
    let (channels, alpha) = match args.split_once('/') {
        Some((channels, alpha)) => (channels, Some(alpha.trim())),
        None => (args, None),
    };
    let mut parts: Vec<&str> = channels
        .split(|c: char| c == ',' || c.is_ascii_whitespace())
        .filter(|part| !part.is_empty())
        .collect();
    let alpha = match (alpha, parts.len()) {
        (Some(alpha), 3) => Some(alpha),
        (None, 4) if name == "hsla" || name == "hsl" => parts.pop(),
        (None, 3) => None,
        _ => return None,
    };
    let [x, y, z] = parts.as_slice() else {
        return None;
    };
    let alpha = match alpha {
        None => 1.0,
        Some(text) => parse_component(text, 1.0)?.clamp(0.0, 1.0),
    };
    let rgb = match name {
        "hsl" | "hsla" => hsl_to_rgb([parse_hue(x)?, parse_fraction(y)?, parse_fraction(z)?]),
        "hwb" => hwb_to_rgb([parse_hue(x)?, parse_fraction(y)?, parse_fraction(z)?]),
        "lab" => lab_to_rgb([
            parse_component(x, 100.0)?,
            parse_component(y, 125.0)?,
            parse_component(z, 125.0)?,
        ]),
        "lch" => lab_to_rgb(rectangular([
            parse_component(x, 100.0)?,
            parse_component(y, 150.0)?,
            parse_hue(z)?,
        ])),
        "oklab" => oklab_to_rgb([
            parse_component(x, 1.0)?,
            parse_component(y, 0.4)?,
            parse_component(z, 0.4)?,
        ]),
        "oklch" => oklab_to_rgb(rectangular([
            parse_component(x, 1.0)?,
            parse_component(y, 0.4)?,
            parse_hue(z)?,
        ])),
        _ => return None,
    };
    Some(CssColor {
        r: to_byte(rgb[0]),
        g: to_byte(rgb[1]),
        b: to_byte(rgb[2]),
        a: to_byte(alpha),
    })
}

/// Evaluates a complete `color-mix(...)` expression to an sRGB color.
///
/// `current` is the element's computed `color`, substituted for
/// `currentcolor` operands. Supported interpolation spaces are `srgb`,
/// `srgb-linear`, `oklab`, `oklch`, `lab`, `lch`, `hsl`, and `hwb`, with an
/// optional `shorter|longer|increasing|decreasing hue` for polar spaces.
/// Wide-gamut and XYZ spaces are not supported and return `None`.
/// Percentages follow CSS Color 5: omitted ones are completed to 100%, sums
/// above 100% are normalized, and sums below 100% scale the result alpha.
pub fn resolve_color_mix(value: &str, current: Option<&str>) -> Option<CssColor> {
    let lower = value.trim().to_ascii_lowercase();
    let args = lower.strip_prefix("color-mix(")?.strip_suffix(')')?;
    mix_colors(args, current)
}

/// Rewrites every `color-mix(...)` call inside `value` to `rgb()`/`rgba()`.
///
/// Used by the cascade after `var()` substitution so any property, such as
/// gradient stops or shadows, sees a plain color. `current` is substituted
/// for `currentcolor` operands. Calls that cannot be evaluated are left
/// untouched, so the property stays invalid downstream.
pub fn resolve_color_functions(value: &str, current: Option<&str>) -> String {
    const CALL: &str = "color-mix(";
    let lower = value.to_ascii_lowercase();
    if !lower.contains(CALL) {
        return value.to_owned();
    }
    let mut out = String::new();
    let mut index = 0;
    while let Some(found) = lower[index..].find(CALL) {
        let start = index + found;
        let boundary = !lower[..start]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '-');
        let open = start + CALL.len() - 1;
        let mut depth = 0usize;
        let mut end = None;
        for (offset, c) in lower[open..].char_indices() {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(open + offset + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(end) = end.filter(|_| boundary) else {
            out.push_str(&value[index..start + CALL.len()]);
            index = start + CALL.len();
            continue;
        };
        out.push_str(&value[index..start]);
        // Resolve nested calls inside the arguments first.
        let inner = resolve_color_functions(&value[start + CALL.len()..end - 1], current);
        match mix_colors(&inner.to_ascii_lowercase(), current) {
            Some(c) if c.a == 255 => out.push_str(&format!("rgb({}, {}, {})", c.r, c.g, c.b)),
            Some(c) => out.push_str(&format!(
                "rgba({}, {}, {}, {})",
                c.r,
                c.g,
                c.b,
                (f64::from(c.a) / 255.0 * 1000.0).round() / 1000.0
            )),
            None => out.push_str(&value[start..end]),
        }
        index = end;
    }
    out.push_str(&value[index..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_color;

    fn rgba(r: u8, g: u8, b: u8, a: u8) -> CssColor {
        CssColor { r, g, b, a }
    }

    #[test]
    fn color_mix_srgb_halves() {
        assert_eq!(
            parse_color("color-mix(in srgb, #ff0000 50%, #0000ff)"),
            Some(rgba(128, 0, 128, 255))
        );
        assert_eq!(
            parse_color("color-mix(in srgb, red, blue)"),
            Some(rgba(128, 0, 128, 255))
        );
    }

    #[test]
    fn color_mix_percentages_normalize() {
        assert_eq!(
            parse_color("color-mix(in srgb, white 25%, black)"),
            Some(rgba(64, 64, 64, 255))
        );
        assert_eq!(
            parse_color("color-mix(in srgb, white 60%, black 60%)"),
            Some(rgba(128, 128, 128, 255))
        );
        assert_eq!(
            parse_color("color-mix(in srgb, white 20%, white 20%)"),
            Some(rgba(255, 255, 255, 102))
        );
        assert_eq!(parse_color("color-mix(in srgb, red 0%, blue 0%)"), None);
    }

    #[test]
    fn color_mix_oklab_and_oklch() {
        let mixed = parse_color("color-mix(in oklab, white, black)").unwrap();
        assert!((i32::from(mixed.r) - 99).abs() <= 2, "{mixed:?}");
        let mixed = parse_color("color-mix(in oklch, red, red)").unwrap();
        assert!(mixed.r >= 253 && mixed.g <= 3 && mixed.b <= 3, "{mixed:?}");
        let mixed = parse_color("color-mix(in oklch, red, blue)").unwrap();
        assert!(mixed.r > 100 && mixed.b > 100, "{mixed:?}");
    }

    #[test]
    fn color_mix_hsl_and_transparent() {
        assert_eq!(
            parse_color("color-mix(in hsl, hsl(0 100% 50%), hsl(120 100% 50%))"),
            Some(rgba(255, 255, 0, 255))
        );
        assert_eq!(
            parse_color("color-mix(in srgb, red, transparent)"),
            Some(rgba(255, 0, 0, 128))
        );
    }

    #[test]
    fn color_mix_current_color_and_rewriting() {
        assert_eq!(
            resolve_color_mix("color-mix(in srgb, currentcolor, white)", Some("black")),
            Some(rgba(128, 128, 128, 255))
        );
        assert_eq!(
            resolve_color_functions(
                "linear-gradient(color-mix(in srgb, red, blue), green)",
                None
            ),
            "linear-gradient(rgb(128, 0, 128), green)"
        );
        assert_eq!(resolve_color_functions("red", None), "red");
    }

    #[test]
    fn color_functions_parse() {
        assert_eq!(parse_color("hsl(120 100% 25%)"), Some(rgba(0, 128, 0, 255)));
        assert_eq!(parse_color("hwb(0 0% 0%)"), Some(rgba(255, 0, 0, 255)));
        let red = parse_color("oklch(62.8% 0.2577 29.23)").unwrap();
        assert!(red.r >= 253 && red.g <= 3, "{red:?}");
        let red = parse_color("lab(54.29% 80.8 69.89)").unwrap();
        assert!(red.r >= 253 && red.g <= 3, "{red:?}");
    }
}
