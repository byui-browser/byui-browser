//! Parse-time validation of declaration values (CSS Syntax 3 §5.4.4).
//!
//! A declaration whose value is invalid for its property must be ignored, so
//! that an earlier declaration or a lower-priority rule applies instead. That
//! is what makes fallbacks such as `display: -webkit-box; display: flex` or
//! `height: 100px; height: fit-content` work.
//!
//! Only properties the engine consumes have a validator. Each accepts what the
//! layout crate understands for the property, including legacy aliases, and
//! nothing else. Properties without a validator accept every value.
//! `var()` references cannot be checked until computed-value time, so values
//! that contain one are always kept; CSS-wide keywords are always valid.

use crate::values::{parse_length, parse_number, parse_percentage};

/// CSS-wide keywords, valid for every property.
const CSS_WIDE_KEYWORDS: [&str; 5] = ["inherit", "initial", "unset", "revert", "revert-layer"];

/// Whether `value` is a valid specified value for the longhand `property`.
///
/// `value` must not carry `!important`. Unknown properties, custom
/// properties, and properties without a validator are valid. Values that
/// contain `var()` and pending shorthand substitutions are valid.
pub(crate) fn is_valid_value(property: &str, value: &str) -> bool {
    let value = value.trim();
    if property.starts_with("--")
        || value.starts_with('\u{1}')
        || value.to_ascii_lowercase().contains("var(")
    {
        return true;
    }
    let lower = value.to_ascii_lowercase();
    if CSS_WIDE_KEYWORDS.contains(&lower.as_str()) {
        return true;
    }
    let one_of = |keywords: &[&str]| keywords.contains(&lower.as_str());
    // Area and line names are case-sensitive, so the grid parsers see the
    // value as written.
    if let Some(valid) = crate::grid::validate_longhand(property, value) {
        return valid;
    }
    match property {
        "display" => valid_display(&lower),
        "position" => one_of(&[
            "static",
            "relative",
            "absolute",
            "fixed",
            "sticky",
            "-webkit-sticky",
        ]),
        "float" => one_of(&["none", "left", "right", "inline-start", "inline-end"]),
        "clear" => one_of(&[
            "none",
            "left",
            "right",
            "both",
            "inline-start",
            "inline-end",
        ]),
        "visibility" => one_of(&["visible", "hidden", "collapse"]),
        "box-sizing" => one_of(&["content-box", "border-box"]),
        "overflow-x" | "overflow-y" => {
            one_of(&["visible", "hidden", "clip", "scroll", "auto", "overlay"])
        }
        "width" | "min-width" => length_percentage(&lower, Allow::AUTO | Allow::INTRINSIC),
        "max-width" => length_percentage(&lower, Allow::NONE | Allow::INTRINSIC),
        "height" | "min-height" => length_percentage(&lower, Allow::AUTO),
        "max-height" => length_percentage(&lower, Allow::NONE),
        "margin-top" | "margin-right" | "margin-bottom" | "margin-left" | "top" | "right"
        | "bottom" | "left" => length_percentage(&lower, Allow::AUTO | Allow::NEGATIVE),
        "padding-top" | "padding-right" | "padding-bottom" | "padding-left" => {
            length_percentage(&lower, Allow::EMPTY)
        }
        "flex-basis" => length_percentage(&lower, Allow::AUTO),
        "flex-grow" | "flex-shrink" => parse_number(&lower).is_some_and(|number| number >= 0.0),
        "flex-direction" => one_of(&["row", "row-reverse", "column", "column-reverse"]),
        "flex-wrap" => one_of(&["nowrap", "wrap", "wrap-reverse"]),
        "align-items" | "align-self" | "align-content" | "justify-content" => {
            valid_alignment(&lower)
        }
        "text-align" => one_of(&[
            "start",
            "end",
            "left",
            "right",
            "center",
            "justify",
            "match-parent",
            "-webkit-left",
            "-webkit-right",
            "-webkit-center",
            "-moz-left",
            "-moz-right",
            "-moz-center",
        ]),
        "white-space" => one_of(&[
            "normal",
            "nowrap",
            "pre",
            "pre-wrap",
            "pre-line",
            "break-spaces",
        ]),
        "vertical-align" => {
            one_of(&[
                "baseline",
                "sub",
                "super",
                "top",
                "text-top",
                "middle",
                "bottom",
                "text-bottom",
            ]) || length_percentage(&lower, Allow::NEGATIVE)
        }
        "color"
        | "background-color"
        | "outline-color"
        | "border-top-color"
        | "border-right-color"
        | "border-bottom-color"
        | "border-left-color" => valid_color(&lower),
        // One or two non-negative lengths (CSS 2.2 §17.6.1).
        "border-spacing" => {
            let parts: Vec<&str> = lower.split_ascii_whitespace().collect();
            (1..=2).contains(&parts.len())
                && parts
                    .iter()
                    .all(|part| parse_length(part).is_some_and(|length| length.value >= 0.0))
        }
        "border-top-width" | "border-right-width" | "border-bottom-width" | "border-left-width" => {
            one_of(&["thin", "medium", "thick"])
                || parse_length(&lower).is_some_and(|length| length.value >= 0.0)
        }
        "border-top-style" | "border-right-style" | "border-bottom-style" | "border-left-style" => {
            one_of(&[
                "none", "hidden", "dotted", "dashed", "solid", "double", "groove", "ridge",
                "inset", "outset",
            ])
        }
        "font-weight" => {
            one_of(&["normal", "bold", "bolder", "lighter"])
                || parse_number(&lower).is_some_and(|weight| (1.0..=1000.0).contains(&weight))
        }
        "font-style" => valid_font_style(&lower),
        "opacity" => parse_percentage(&lower)
            .or_else(|| parse_number(&lower))
            .is_some(),
        "z-index" => lower == "auto" || valid_integer(&lower),
        "background-image"
        | "background-position"
        | "background-size"
        | "background-repeat"
        | "background-origin"
        | "background-clip" => crate::background::is_valid_longhand(property, &lower),
        _ => true,
    }
}

/// Which special values a length-percentage property accepts.
#[derive(Clone, Copy)]
struct Allow(u8);

impl Allow {
    /// Nothing special: non-negative lengths and percentages only.
    const EMPTY: Self = Self(0);
    /// `auto`.
    const AUTO: Self = Self(1);
    /// Negative lengths and percentages.
    const NEGATIVE: Self = Self(2);
    /// `min-content`, `max-content`, and `fit-content`.
    const INTRINSIC: Self = Self(4);
    /// `none`.
    const NONE: Self = Self(8);

    fn has(self, flag: Self) -> bool {
        self.0 & flag.0 != 0
    }
}

impl std::ops::BitOr for Allow {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// Validates a lowercase `<length-percentage>` with the extras in `allow`.
///
/// `calc()`, `min()`, `max()`, and `clamp()` are accepted when their
/// parentheses are closed; their arguments are checked at computed-value time.
fn length_percentage(value: &str, allow: Allow) -> bool {
    match value {
        "auto" => return allow.has(Allow::AUTO),
        "none" => return allow.has(Allow::NONE),
        "min-content" | "max-content" | "fit-content" => return allow.has(Allow::INTRINSIC),
        _ => {}
    }
    if ["calc(", "min(", "max(", "clamp("]
        .iter()
        .any(|function| value.starts_with(function))
    {
        return value.ends_with(')');
    }
    let amount = match parse_percentage(value) {
        Some(percent) => percent,
        None => match parse_length(value) {
            Some(length) => length.value,
            None => return false,
        },
    };
    allow.has(Allow::NEGATIVE) || amount >= 0.0
}

/// Whether `value` (lowercase) is a signed decimal integer.
fn valid_integer(value: &str) -> bool {
    let digits = value.strip_prefix(['+', '-']).unwrap_or(value);
    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
}

/// Validates `display`, covering the single-keyword and multi-keyword
/// syntaxes plus the legacy `-webkit-` flexbox spellings (which expansion
/// rewrites to `flex` and `inline-flex` before validation).
fn valid_display(value: &str) -> bool {
    const SINGLE: [&str; 28] = [
        "none",
        "contents",
        "block",
        "list-item",
        "inline",
        "ruby",
        "ruby-base",
        "ruby-text",
        "ruby-base-container",
        "ruby-text-container",
        "inline-block",
        "inline-grid",
        "inline-table",
        "inline-flex",
        "flex",
        "grid",
        "table",
        "flow-root",
        "table-row-group",
        "table-header-group",
        "table-footer-group",
        "table-row",
        "table-cell",
        "table-column-group",
        "table-column",
        "table-caption",
        "-webkit-box",
        "-webkit-inline-box",
    ];
    if SINGLE.contains(&value) {
        return true;
    }
    let mut count = 0;
    let (mut outside, mut inside) = (false, false);
    for keyword in value.split_ascii_whitespace() {
        count += 1;
        match keyword {
            "block" | "inline" if !outside => outside = true,
            "flow" | "flow-root" | "flex" | "grid" | "table" if !inside => inside = true,
            "list-item" => {}
            _ => return false,
        }
    }
    count > 0
}

/// Validates an alignment value: up to three keywords such as `center`,
/// `space-between`, `safe end`, or `first baseline`.
fn valid_alignment(value: &str) -> bool {
    const KEYWORDS: [&str; 25] = [
        "normal",
        "stretch",
        "center",
        "start",
        "end",
        "flex-start",
        "flex-end",
        "self-start",
        "self-end",
        "left",
        "right",
        "baseline",
        "first",
        "last",
        "safe",
        "unsafe",
        "space-between",
        "space-around",
        "space-evenly",
        "auto",
        "legacy",
        "-webkit-center",
        "-webkit-left",
        "-webkit-right",
        "-webkit-auto",
    ];
    let mut count = 0;
    for keyword in value.split_ascii_whitespace() {
        count += 1;
        if !KEYWORDS.contains(&keyword) {
            return false;
        }
    }
    (1..=3).contains(&count)
}

/// Validates `font-style`: `normal`, `italic`, or `oblique` with an optional
/// angle.
fn valid_font_style(value: &str) -> bool {
    if matches!(value, "normal" | "italic" | "oblique") {
        return true;
    }
    let Some(angle) = value.strip_prefix("oblique") else {
        return false;
    };
    let angle = angle.trim();
    ["deg", "grad", "rad", "turn"].iter().any(|unit| {
        angle
            .strip_suffix(unit)
            .is_some_and(|number| parse_number(number).is_some())
    })
}

/// Named colors, system colors, and the other color keywords of CSS Color 4.
const COLOR_KEYWORDS: &str = "transparent currentcolor aliceblue antiquewhite aqua aquamarine \
azure beige bisque black blanchedalmond blue blueviolet brown burlywood cadetblue chartreuse \
chocolate coral cornflowerblue cornsilk crimson cyan darkblue darkcyan darkgoldenrod darkgray \
darkgreen darkgrey darkkhaki darkmagenta darkolivegreen darkorange darkorchid darkred darksalmon \
darkseagreen darkslateblue darkslategray darkslategrey darkturquoise darkviolet deeppink \
deepskyblue dimgray dimgrey dodgerblue firebrick floralwhite forestgreen fuchsia gainsboro \
ghostwhite gold goldenrod gray green greenyellow grey honeydew hotpink indianred indigo ivory \
khaki lavender lavenderblush lawngreen lemonchiffon lightblue lightcoral lightcyan \
lightgoldenrodyellow lightgray lightgreen lightgrey lightpink lightsalmon lightseagreen \
lightskyblue lightslategray lightslategrey lightsteelblue lightyellow lime limegreen linen \
magenta maroon mediumaquamarine mediumblue mediumorchid mediumpurple mediumseagreen \
mediumslateblue mediumspringgreen mediumturquoise mediumvioletred midnightblue mintcream \
mistyrose moccasin navajowhite navy oldlace olive olivedrab orange orangered orchid \
palegoldenrod palegreen paleturquoise palevioletred papayawhip peachpuff peru pink plum \
powderblue purple rebeccapurple red rosybrown royalblue saddlebrown salmon sandybrown seagreen \
seashell sienna silver skyblue slateblue slategray slategrey snow springgreen steelblue tan teal \
thistle tomato turquoise violet wheat white whitesmoke yellow yellowgreen canvas canvastext \
linktext visitedtext activetext buttonface buttontext buttonborder field fieldtext highlight \
highlighttext graytext mark marktext selecteditem selecteditemtext accentcolor accentcolortext \
activeborder activecaption appworkspace background buttonhighlight buttonshadow captiontext \
inactiveborder inactivecaption inactivecaptiontext infobackground infotext menu menutext \
scrollbar threeddarkshadow threedface threedhighlight threedlightshadow threedshadow window \
windowframe windowtext";

/// Validates a lowercase `<color>`: everything [`crate::parse_color`]
/// accepts, plus the other CSS Color 4 spellings (named and system colors,
/// `#rgba`/`#rrggbbaa`, and the color functions), which layout ignores but
/// which are valid CSS.
pub(crate) fn valid_color(value: &str) -> bool {
    if crate::parse_color(value).is_some() {
        return true;
    }
    if let Some(hex) = value.strip_prefix('#') {
        return matches!(hex.len(), 3 | 4 | 6 | 8)
            && hex.bytes().all(|byte| byte.is_ascii_hexdigit());
    }
    if let Some((name, rest)) = value.split_once('(') {
        return rest.ends_with(')')
            && matches!(
                name.trim(),
                "rgb"
                    | "rgba"
                    | "hsl"
                    | "hsla"
                    | "hwb"
                    | "lab"
                    | "lch"
                    | "oklab"
                    | "oklch"
                    | "color"
                    | "color-mix"
                    | "light-dark"
            );
    }
    COLOR_KEYWORDS
        .split_ascii_whitespace()
        .any(|name| name == value)
}
