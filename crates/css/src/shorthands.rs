//! Shorthand property expansion (CSS Cascading and Inheritance 4 §1.2).
//!
//! Shorthands are expanded to their longhands before the cascade so that, for
//! example, an author `margin: 0` competes with a user-agent `margin-top`.

use crate::Declaration;

const SIDES: [&str; 4] = ["top", "right", "bottom", "left"];

/// The `border-*-radius` longhands, in the order `border-radius` lists them.
const CORNERS: [&str; 4] = ["top-left", "top-right", "bottom-right", "bottom-left"];

/// CSS-wide keywords, which a shorthand copies to each longhand unchanged.
pub(crate) const CSS_WIDE_KEYWORDS: [&str; 5] =
    ["inherit", "initial", "unset", "revert", "revert-layer"];

/// Expands one declaration into the longhand declarations it sets.
///
/// The box shorthands `margin` and `padding` are expanded using the
/// one-to-four value rule, as is `inset`, which sets the `top`, `right`,
/// `bottom`, and `left` longhands (CSS Positioned Layout 3 §3.1). `border-radius` is expanded to the four
/// `border-*-radius` longhands (CSS Backgrounds 3 §5.1): the values before an
/// optional `/` are the horizontal radii and the values after it the vertical
/// radii, each following the one-to-four value rule starting at the top-left
/// corner. A longhand gets `"<horizontal> <vertical>"`, or just the
/// horizontal radius when there is no `/`. Values are not validated here.
///
/// `animation` is expanded to the eight `animation-*` longhands, each a
/// comma-separated list with one entry per animation (CSS Animations 1
/// §3.10). The supported WebKit animation and flexbox aliases normalize to
/// their standard property names; legacy box alignment values are translated
/// to their modern flex equivalents.
/// `background` expands to `background-color`, `-image`, `-position`,
/// `-size`, and `-repeat`, resetting omitted ones; attachment, origin, and
/// clip components and unrecognized ones are ignored. Numeric `flex` forms and the common
/// `-webkit-flex`, `-webkit-box-flex`, `-webkit-box-sizing`,
/// `-webkit-background-size`, and `-webkit-box-shadow` aliases map to the corresponding supported longhands.
/// `font` expands to `font-style`, `font-variant`, `font-weight`,
/// `font-stretch`, `font-size`, `line-height`, and `font-family`, resetting
/// omitted components to `normal` (CSS Fonts 4 §2.8). System font keywords
/// such as `caption` are not supported and drop the declaration. `overflow`
/// expands to `overflow-x` and `overflow-y`. The logical box shorthands
/// `margin-block`, `margin-inline`, `padding-block`, `padding-inline`,
/// `inset-block`, and `inset-inline` take
/// one or two values and set their `-start` and `-end` longhands (CSS Logical
/// Properties 1 §4.4); the cascade maps those to physical sides. The `-webkit-`, `-ms-`,
/// `-moz-`, and `-o-` prefixed `transform` and `transform-origin` map to the
/// standard properties.
/// The grid shorthands (`grid`, `grid-template`, `grid-row`, `grid-column`,
/// `grid-area`), `gap` and its legacy `grid-gap` / `grid-row-gap` /
/// `grid-column-gap` spellings, and the `place-items`, `place-content`, and
/// `place-self` alignment shorthands expand as [`crate::grid`] describes.
/// `outline` expands width, style, and color. `text-decoration` currently
/// expands its line component; style, thickness, and explicit color are not
/// interpreted.
///
/// Other declarations are returned unchanged. An invalid shorthand value
/// expands to nothing, matching CSS's rule that invalid declarations are
/// dropped. CSS-wide keywords such as `inherit` are copied to every longhand.
///
/// A shorthand whose value uses `var()` cannot be expanded until the
/// variables are known, so each of its longhands gets a pending-substitution
/// value instead (CSS Variables 1 §3.2). The cascade resolves it at
/// computed-value time with [`resolve_pending`]: the variables are
/// substituted into the shorthand's value, which is then expanded, and the
/// longhand takes its part. Pending values are opaque; read them only
/// through [`pending_shorthand`].
pub fn expand(declaration: &Declaration) -> Vec<Declaration> {
    if !declaration.property.starts_with("--") && contains_var(&declaration.value) {
        // A shorthand's longhands are what its CSS-wide keyword sets.
        let longhands = expand_now(&Declaration {
            property: declaration.property.clone(),
            value: "initial".to_owned(),
        });
        let is_shorthand = !(longhands.len() == 1 && longhands[0].property == declaration.property);
        if is_shorthand {
            let pending = format!(
                "{PENDING}{}{PENDING}{}",
                declaration.property, declaration.value
            );
            return longhands
                .into_iter()
                .map(|longhand| Declaration {
                    property: longhand.property,
                    value: pending.clone(),
                })
                .collect();
        }
    }
    expand_now(declaration)
}

/// Delimits the parts of a pending-substitution value. Control characters
/// cannot appear in a parsed declaration value, so it never collides with a
/// real one.
const PENDING: &str = "\u{1}pending-substitution\u{1}";

/// Whether `value` holds a `var()` reference, ignoring ASCII case.
fn contains_var(value: &str) -> bool {
    value.to_ascii_lowercase().contains("var(")
}

/// The shorthand property and its unsubstituted value when `value` is a
/// pending-substitution value made by [`expand`]; `None` otherwise.
pub fn pending_shorthand(value: &str) -> Option<(&str, &str)> {
    value.strip_prefix(PENDING)?.split_once(PENDING)
}

/// The value of `longhand` once its pending shorthand has been substituted:
/// `substituted` is the shorthand's value with every `var()` replaced. The
/// shorthand is expanded and `longhand`'s part returned; `None` means the
/// substituted value is invalid, which makes the longhand invalid at
/// computed-value time (it then behaves as `unset`).
pub fn resolve_pending(shorthand: &str, substituted: &str, longhand: &str) -> Option<String> {
    expand_now(&Declaration {
        property: shorthand.to_owned(),
        value: substituted.to_owned(),
    })
    .into_iter()
    .find(|declaration| declaration.property == longhand)
    .map(|declaration| declaration.value)
}

/// [`expand`] for a value without pending `var()` references.
fn expand_now(declaration: &Declaration) -> Vec<Declaration> {
    // `-ms-`, `-moz-`, and `-o-` only ever prefixed the transform properties
    // this engine supports; other prefixed properties pass through unchanged.
    for prefix in ["-ms-", "-moz-", "-o-"] {
        if let Some(property) = declaration.property.strip_prefix(prefix)
            && matches!(property, "transform" | "transform-origin")
        {
            return vec![Declaration {
                property: property.to_owned(),
                value: declaration.value.clone(),
            }];
        }
    }
    // WebKit's 2009 flexbox syntax used both `-webkit-align-items` and the
    // older `-webkit-box-align` spelling. Normalize both to the flexbox
    // longhand consumed by layout so the aliases affect rendered geometry,
    // rather than merely being retained as unknown declarations.
    if let Some(property) = declaration.property.strip_prefix("-webkit-") {
        let (property, value) = match property {
            "box-align" => ("align-items", legacy_box_align(&declaration.value)),
            "box-pack" => ("justify-content", legacy_box_pack(&declaration.value)),
            "align-items" | "align-self" | "align-content" | "justify-content" | "animation"
            | "transform" | "transform-origin" => (property, declaration.value.clone()),
            "box-shadow" => ("box-shadow", declaration.value.clone()),
            "box-sizing" => ("box-sizing", declaration.value.clone()),
            "background-size" => ("background-size", declaration.value.clone()),
            "box-flex" => ("flex-grow", declaration.value.clone()),
            "box-orient" => ("flex-direction", legacy_box_orient(&declaration.value)),
            "flex" => return expand_flex(&declaration.value),
            "flex-flow" => return expand_flex_flow(&declaration.value),
            "flex-wrap" | "flex-direction" | "order" => (property, declaration.value.clone()),
            "mask-composite" => ("mask-composite", legacy_mask_composite(&declaration.value)),
            _ => match webkit_alias(property) {
                Some(standard) => {
                    return expand(&Declaration {
                        property: standard,
                        value: declaration.value.clone(),
                    });
                }
                None => return vec![declaration.clone()],
            },
        };
        return expand(&Declaration {
            property: property.to_owned(),
            value,
        });
    }
    if let Some(longhands) =
        crate::grid::expand_shorthand(&declaration.property, &declaration.value)
    {
        return longhands;
    }
    if declaration.property == "display" {
        return vec![Declaration {
            property: "display".to_owned(),
            value: legacy_display(&declaration.value),
        }];
    }
    if declaration.property == "background" {
        return crate::background::expand(&declaration.value);
    }
    if declaration.property == "mask" {
        return crate::mask::expand(&declaration.value);
    }
    if declaration.property == "outline" {
        return expand_outline(&declaration.value);
    }
    if declaration.property == "text-decoration" {
        return vec![Declaration {
            property: "text-decoration-line".to_owned(),
            value: declaration.value.clone(),
        }];
    }
    if declaration.property == "flex" {
        return expand_flex(&declaration.value);
    }
    if declaration.property == "flex-flow" {
        return expand_flex_flow(&declaration.value);
    }
    if declaration.property == "container" {
        // `container: <name> [/ <type>]`; without a type it is `normal`.
        let value = declaration.value.trim();
        let (name, kind) = match value.split_once('/') {
            Some((name, kind)) => (name.trim(), kind.trim()),
            None if CSS_WIDE_KEYWORDS
                .iter()
                .any(|word| value.eq_ignore_ascii_case(word)) =>
            {
                (value, value)
            }
            None => (value, "normal"),
        };
        return vec![
            Declaration {
                property: "container-name".to_owned(),
                value: name.to_owned(),
            },
            Declaration {
                property: "container-type".to_owned(),
                value: kind.to_owned(),
            },
        ];
    }
    if declaration.property == "font" {
        return expand_font(&declaration.value).unwrap_or_else(|| {
            log::debug!(
                "dropping invalid font shorthand value `{}`",
                declaration.value
            );
            Vec::new()
        });
    }
    if declaration.property == "overflow" {
        return expand_overflow(&declaration.value);
    }
    if matches!(declaration.property.as_str(), "overflow-x" | "overflow-y")
        && !valid_overflow_value(&declaration.value)
    {
        log::debug!(
            "dropping invalid {} value `{}`",
            declaration.property,
            declaration.value
        );
        return Vec::new();
    }
    if declaration.property.starts_with("border-")
        && declaration.property.ends_with("-width")
        && ["top", "right", "bottom", "left"]
            .iter()
            .any(|side| declaration.property == format!("border-{side}-width"))
        && !valid_border_width(&declaration.value)
    {
        log::debug!(
            "dropping invalid {} value `{}`",
            declaration.property,
            declaration.value
        );
        return Vec::new();
    }
    if declaration.property == "-webkit-overflow-scrolling"
        && !CSS_WIDE_KEYWORDS
            .iter()
            .any(|keyword| declaration.value.eq_ignore_ascii_case(keyword))
        && !matches!(
            declaration.value.to_ascii_lowercase().as_str(),
            "auto" | "touch"
        )
    {
        log::debug!(
            "dropping invalid -webkit-overflow-scrolling value `{}`",
            declaration.value
        );
        return Vec::new();
    }
    if matches!(
        declaration.property.as_str(),
        "margin-block"
            | "margin-inline"
            | "padding-block"
            | "padding-inline"
            | "inset-block"
            | "inset-inline"
    ) {
        return expand_logical_pair(declaration);
    }
    if matches!(
        declaration.property.as_str(),
        "border"
            | "border-top"
            | "border-right"
            | "border-bottom"
            | "border-left"
            | "border-inline-start"
            | "border-inline-end"
            | "border-block-start"
            | "border-block-end"
    ) {
        return expand_border(declaration);
    }
    if matches!(
        declaration.property.as_str(),
        "border-color" | "border-width" | "border-style"
    ) {
        let parts = split_components(&declaration.value);
        return one_to_four(&parts)
            .map(|values| {
                SIDES
                    .iter()
                    .zip(values)
                    .map(|(side, value)| Declaration {
                        property: format!("border-{side}-{}", &declaration.property[7..]),
                        value: value.to_owned(),
                    })
                    .collect()
            })
            .unwrap_or_default();
    }
    let prefix = match declaration.property.as_str() {
        "margin" => "margin",
        "padding" => "padding",
        "inset" => "inset",
        "border-radius" => return expand_border_radius(&declaration.value),
        "animation" => {
            return crate::animation::expand_shorthand(&declaration.value).unwrap_or_else(|| {
                log::debug!(
                    "dropping invalid animation shorthand value `{}`",
                    declaration.value
                );
                Vec::new()
            });
        }
        _ => return vec![declaration.clone()],
    };
    let parts = split_components(&declaration.value);
    let Some(sides) = one_to_four(&parts) else {
        log::debug!(
            "dropping invalid {prefix} shorthand value `{}`",
            declaration.value
        );
        return Vec::new();
    };
    log::trace!("expanding {prefix} shorthand `{}`", declaration.value);
    SIDES
        .iter()
        .zip(sides)
        .map(|(side, value)| Declaration {
            // `inset` sets the bare side properties.
            property: if prefix == "inset" {
                (*side).to_owned()
            } else {
                format!("{prefix}-{side}")
            },
            value: value.to_owned(),
        })
        .collect()
}

/// The standard property a `-webkit-` prefixed legacy property (given without
/// the prefix) aliases, when the value syntax is unchanged.
///
/// Covers the flow-relative `-webkit-margin-*`, `-webkit-padding-*`, and
/// `-webkit-border-*` spellings (`before`/`after`/`start`/`end` become the
/// block/inline start/end logical properties, which the cascade resolves
/// through `direction` and `writing-mode`), plus `background-clip`,
/// `transition*`, `animation-*`, `mask*`, `appearance`, and `line-clamp`.
/// Limitation: aliasing only renames the property. `background-clip: text`
/// is accepted but not painted (the clip stays `border-box`).
/// `-webkit-mask-composite` additionally needs value translation and is
/// handled by [`legacy_mask_composite`]. Properties with no standard
/// counterpart here (for example `-webkit-margin-before-collapse`) return
/// `None`.
fn webkit_alias(property: &str) -> Option<String> {
    for head in ["margin", "padding", "border"] {
        let Some(rest) = property
            .strip_prefix(head)
            .and_then(|r| r.strip_prefix('-'))
        else {
            continue;
        };
        let (edge, tail) = match rest.split_once('-') {
            Some((edge, tail)) => (edge, Some(tail)),
            None => (rest, None),
        };
        let logical = match edge {
            "before" => "block-start",
            "after" => "block-end",
            "start" => "inline-start",
            "end" => "inline-end",
            _ => return None,
        };
        return match (head, tail) {
            ("border", Some("color" | "style" | "width")) | ("border", None) => Some(format!(
                "border-{logical}{}",
                tail.map_or(String::new(), |t| format!("-{t}"))
            )),
            ("margin" | "padding", None) => Some(format!("{head}-{logical}")),
            _ => None,
        };
    }
    match property {
        "background-clip" | "appearance" | "line-clamp" | "transition" | "mask" => {
            Some(property.to_owned())
        }
        _ if property.starts_with("transition-")
            || property.starts_with("animation-")
            || property.starts_with("mask-") =>
        {
            Some(property.to_owned())
        }
        _ => None,
    }
}

/// Translates the legacy `-webkit-mask-composite` keywords in a
/// comma-separated list to `mask-composite` values: `source-over` is `add`,
/// `source-in` is `intersect`, `source-out` is `subtract`, and `xor` is
/// `exclude`. Other tokens (including `clear`, `copy`, and the standard
/// keywords) pass through unchanged.
fn legacy_mask_composite(value: &str) -> String {
    value
        .split(',')
        .map(|item| match item.trim().to_ascii_lowercase().as_str() {
            "source-over" => "add".to_owned(),
            "source-in" => "intersect".to_owned(),
            "source-out" => "subtract".to_owned(),
            "xor" => "exclude".to_owned(),
            other => other.to_owned(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Maps the legacy WebKit `display` spellings to their standard flexbox
/// equivalents: `-webkit-box` and `-webkit-flex` are `flex`, and
/// `-webkit-inline-box` and `-webkit-inline-flex` are `inline-flex`. Other
/// values are returned unchanged.
fn legacy_display(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "-webkit-box" | "-webkit-flex" => "flex".to_owned(),
        "-webkit-inline-box" | "-webkit-inline-flex" => "inline-flex".to_owned(),
        _ => value.to_owned(),
    }
}

/// Maps the legacy `-webkit-box-orient` to `flex-direction`: `vertical` and
/// `block-axis` are `column`, `horizontal` and `inline-axis` are `row`.
fn legacy_box_orient(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "vertical" | "block-axis" => "column".to_owned(),
        "horizontal" | "inline-axis" => "row".to_owned(),
        _ => value.to_owned(),
    }
}

fn legacy_box_align(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "start" => "flex-start".to_owned(),
        "end" => "flex-end".to_owned(),
        "center" | "baseline" | "stretch" => value.trim().to_ascii_lowercase(),
        _ => value.to_owned(),
    }
}

fn legacy_box_pack(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "start" => "flex-start".to_owned(),
        "end" => "flex-end".to_owned(),
        "center" => "center".to_owned(),
        "justify" => "space-between".to_owned(),
        _ => value.to_owned(),
    }
}

/// Expands the width, style, and color components of the outline shorthand.
fn expand_outline(value: &str) -> Vec<Declaration> {
    let trimmed = value.trim();
    let mut components = ["medium", "none", "currentcolor"];
    if CSS_WIDE_KEYWORDS
        .iter()
        .any(|keyword| trimmed.eq_ignore_ascii_case(keyword))
    {
        components = [trimmed; 3];
    } else {
        let mut seen = [false; 3];
        for token in split_components(trimmed) {
            let lower = token.to_ascii_lowercase();
            let index = if matches!(
                lower.as_str(),
                "none" | "auto" | "solid" | "dashed" | "dotted" | "double"
            ) {
                1
            } else if matches!(lower.as_str(), "thin" | "medium" | "thick")
                || crate::values::parse_length(&lower).is_some_and(|length| length.value >= 0.0)
            {
                0
            } else if lower == "currentcolor" || crate::parse_color(token).is_some() {
                2
            } else {
                return Vec::new();
            };
            if seen[index] {
                return Vec::new();
            }
            seen[index] = true;
            components[index] = token;
        }
    }
    ["outline-width", "outline-style", "outline-color"]
        .into_iter()
        .zip(components)
        .map(|(property, value)| Declaration {
            property: property.to_owned(),
            value: value.to_owned(),
        })
        .collect()
}

/// The longhands the `font` shorthand sets, in the order it lists them.
const FONT_LONGHANDS: [&str; 7] = [
    "font-style",
    "font-variant",
    "font-weight",
    "font-stretch",
    "font-size",
    "line-height",
    "font-family",
];

/// Expands `font: [style || variant || weight || stretch]? size[/line-height]? family`.
/// Returns `None` for invalid values, including the unsupported system font
/// keywords.
fn expand_font(value: &str) -> Option<Vec<Declaration>> {
    let value = value.trim();
    let longhands = |values: [&str; 7]| {
        FONT_LONGHANDS
            .into_iter()
            .zip(values)
            .map(|(property, value)| Declaration {
                property: property.to_owned(),
                value: value.to_owned(),
            })
            .collect()
    };
    if CSS_WIDE_KEYWORDS
        .iter()
        .any(|keyword| value.eq_ignore_ascii_case(keyword))
    {
        return Some(longhands([value; 7]));
    }
    // Everything from the first quote or comma on belongs to the family
    // list, so only the part before it is split into keyword tokens.
    let prefix_end = value.find(['"', '\'', ',']).unwrap_or(value.len());
    let mut values = ["normal"; 7];
    let mut seen = [false; 4];
    let mut rest = value;
    loop {
        let trimmed = rest.trim_start();
        let token_end = trimmed
            .find(|c: char| c.is_whitespace())
            .unwrap_or(trimmed.len());
        let offset = value.len() - trimmed.len();
        if token_end == 0 || offset >= prefix_end {
            return None;
        }
        let token = &trimmed[..token_end];
        let lower = token.to_ascii_lowercase();
        let slot = match lower.as_str() {
            "normal" => {
                rest = &trimmed[token_end..];
                continue;
            }
            "italic" | "oblique" => Some(0),
            "small-caps" => Some(1),
            "bold" | "bolder" | "lighter" => Some(2),
            "ultra-condensed" | "extra-condensed" | "condensed" | "semi-condensed"
            | "semi-expanded" | "expanded" | "extra-expanded" | "ultra-expanded" => Some(3),
            _ if crate::fonts::parse_font_weight(token).is_some()
                && token.parse::<f32>().is_ok() =>
            {
                Some(2)
            }
            _ => None,
        };
        match slot {
            Some(slot) if !seen[slot] => {
                seen[slot] = true;
                values[slot] = token;
                rest = &trimmed[token_end..];
            }
            Some(_) => return None,
            None => {
                rest = trimmed;
                break;
            }
        }
    }
    // The size, optionally followed by `/ line-height`, then the family list.
    let size_end = rest
        .find(|c: char| c.is_whitespace() || c == '/')
        .unwrap_or(rest.len());
    let size = &rest[..size_end];
    // The size is validated here; the cascade computes it.
    crate::values::compute_font_size(size, 16.0, 16.0)?;
    values[4] = size;
    let mut after = rest[size_end..].trim_start();
    if let Some(line_height) = after.strip_prefix('/') {
        let line_height = line_height.trim_start();
        let end = line_height
            .find(|c: char| c.is_whitespace())
            .unwrap_or(line_height.len());
        if end == 0 {
            return None;
        }
        values[5] = &line_height[..end];
        after = line_height[end..].trim_start();
    }
    if after.is_empty() {
        return None;
    }
    values[6] = after;
    log::trace!("expanding font shorthand `{value}`");
    Some(longhands(values))
}

/// Expands `overflow: <x> [<y>]` into `overflow-x` and `overflow-y`; one
/// value sets both.
fn expand_overflow(value: &str) -> Vec<Declaration> {
    let parts = split_components(value);
    let is_wide = |value: &str| {
        CSS_WIDE_KEYWORDS
            .iter()
            .any(|keyword| value.eq_ignore_ascii_case(keyword))
    };
    let (x, y) = match parts.as_slice() {
        [both] => (*both, *both),
        [x, y] if !is_wide(x) && !is_wide(y) => (*x, *y),
        _ => {
            log::debug!("dropping invalid overflow shorthand value `{value}`");
            return Vec::new();
        }
    };
    if !valid_overflow_value(x) || !valid_overflow_value(y) {
        log::debug!("dropping invalid overflow shorthand value `{value}`");
        return Vec::new();
    }
    vec![
        Declaration {
            property: "overflow-x".to_owned(),
            value: x.to_owned(),
        },
        Declaration {
            property: "overflow-y".to_owned(),
            value: y.to_owned(),
        },
    ]
}

fn valid_overflow_value(value: &str) -> bool {
    CSS_WIDE_KEYWORDS
        .iter()
        .any(|keyword| value.eq_ignore_ascii_case(keyword))
        || matches!(
            value.to_ascii_lowercase().as_str(),
            "visible" | "hidden" | "clip" | "scroll" | "auto" | "overlay"
        )
}

fn valid_border_width(value: &str) -> bool {
    CSS_WIDE_KEYWORDS
        .iter()
        .any(|keyword| value.eq_ignore_ascii_case(keyword))
        || matches!(
            value.to_ascii_lowercase().as_str(),
            "thin" | "medium" | "thick"
        )
        || crate::values::parse_length(value).is_some_and(|length| length.value >= 0.0)
}

/// Expands `flex-flow` into `flex-direction` and `flex-wrap`. Either keyword
/// may come first; an omitted longhand resets to its initial value, and an
/// invalid value drops the whole declaration.
fn expand_flex_flow(value: &str) -> Vec<Declaration> {
    let trimmed = value.trim();
    if CSS_WIDE_KEYWORDS
        .iter()
        .any(|keyword| trimmed.eq_ignore_ascii_case(keyword))
    {
        return ["flex-direction", "flex-wrap"]
            .into_iter()
            .map(|property| Declaration {
                property: property.to_owned(),
                value: trimmed.to_owned(),
            })
            .collect();
    }
    let (mut direction, mut wrap) = ("row".to_owned(), "nowrap".to_owned());
    let (mut seen_direction, mut seen_wrap) = (false, false);
    let parts = split_components(trimmed);
    if parts.is_empty() || parts.len() > 2 {
        return Vec::new();
    }
    for part in parts {
        let part = part.to_ascii_lowercase();
        match part.as_str() {
            "row" | "row-reverse" | "column" | "column-reverse" if !seen_direction => {
                seen_direction = true;
                direction = part;
            }
            "nowrap" | "wrap" | "wrap-reverse" if !seen_wrap => {
                seen_wrap = true;
                wrap = part;
            }
            _ => return Vec::new(),
        }
    }
    vec![
        Declaration {
            property: "flex-direction".to_owned(),
            value: direction,
        },
        Declaration {
            property: "flex-wrap".to_owned(),
            value: wrap,
        },
    ]
}

/// Expands the numeric and keyword forms of the `flex` shorthand.
fn expand_flex(value: &str) -> Vec<Declaration> {
    if CSS_WIDE_KEYWORDS
        .iter()
        .any(|keyword| value.trim().eq_ignore_ascii_case(keyword))
    {
        return ["flex-grow", "flex-shrink", "flex-basis"]
            .into_iter()
            .map(|property| Declaration {
                property: property.to_owned(),
                value: value.trim().to_owned(),
            })
            .collect();
    }
    let parts = split_components(value);
    let values = match parts.as_slice() {
        ["none"] => ["0", "0", "auto"],
        ["auto"] => ["1", "1", "auto"],
        [grow] if grow.parse::<f32>().is_ok() => [*grow, "1", "0%"],
        [grow, shrink] if grow.parse::<f32>().is_ok() && shrink.parse::<f32>().is_ok() => {
            [*grow, *shrink, "0%"]
        }
        [grow, shrink, basis] if grow.parse::<f32>().is_ok() && shrink.parse::<f32>().is_ok() => {
            [*grow, *shrink, *basis]
        }
        _ => return Vec::new(),
    };
    ["flex-grow", "flex-shrink", "flex-basis"]
        .into_iter()
        .zip(values)
        .map(|(property, value)| Declaration {
            property: property.to_owned(),
            value: value.to_owned(),
        })
        .collect()
}

fn expand_border(declaration: &Declaration) -> Vec<Declaration> {
    let value = declaration.value.trim();
    let mut values = ["medium", "none", "currentcolor"];
    if CSS_WIDE_KEYWORDS.contains(&value) {
        values = [value; 3];
    } else {
        let mut seen = [false; 3];
        for token in split_components(value) {
            let lower = token.to_ascii_lowercase();
            let index = if matches!(
                lower.as_str(),
                "none"
                    | "hidden"
                    | "solid"
                    | "dashed"
                    | "dotted"
                    | "double"
                    | "groove"
                    | "ridge"
                    | "inset"
                    | "outset"
            ) {
                1
            } else if matches!(lower.as_str(), "thin" | "medium" | "thick")
                || crate::values::parse_length(&lower).is_some_and(|v| v.value >= 0.0)
            {
                0
            } else if matches!(lower.as_str(), "currentcolor" | "transparent")
                || crate::parse_color(token).is_some()
            {
                // `parse_color` rejects `transparent`, but it is a valid
                // <color>; layout resolves it to a zero-alpha border color.
                2
            } else {
                return Vec::new();
            };
            if seen[index] {
                return Vec::new();
            }
            seen[index] = true;
            values[index] = token;
        }
        if !seen.iter().any(|v| *v) {
            return Vec::new();
        }
    }
    let side = &declaration.property[declaration.property.len().min(7)..];
    let sides: &[&str] = if declaration.property == "border" {
        &SIDES
    } else {
        std::slice::from_ref(&side)
    };
    sides
        .iter()
        .flat_map(|side| {
            ["width", "style", "color"]
                .iter()
                .zip(values)
                .map(move |(part, value)| Declaration {
                    property: format!("border-{side}-{part}"),
                    value: value.to_owned(),
                })
        })
        .collect()
}

/// Expands a two-value logical box shorthand such as `margin-block: 1px 2px`
/// to its `-start` and `-end` longhands. One value sets both; more than two
/// values are invalid and drop the declaration.
fn expand_logical_pair(declaration: &Declaration) -> Vec<Declaration> {
    let parts = split_components(&declaration.value);
    let (start, end) = match *parts {
        [both] => (both, both),
        [start, end] => (start, end),
        _ => {
            log::debug!(
                "dropping invalid {} shorthand value `{}`",
                declaration.property,
                declaration.value
            );
            return Vec::new();
        }
    };
    [("start", start), ("end", end)]
        .into_iter()
        .map(|(edge, value)| Declaration {
            property: format!("{}-{edge}", declaration.property),
            value: value.to_owned(),
        })
        .collect()
}

/// Applies the one-to-four value rule, returning values for top, right,
/// bottom, and left (or top-left, top-right, bottom-right, and bottom-left).
fn one_to_four<'a>(parts: &[&'a str]) -> Option<[&'a str; 4]> {
    match *parts {
        [all] => Some([all, all, all, all]),
        [vertical, horizontal] => Some([vertical, horizontal, vertical, horizontal]),
        [top, horizontal, bottom] => Some([top, horizontal, bottom, horizontal]),
        [top, right, bottom, left] => Some([top, right, bottom, left]),
        _ => None,
    }
}

/// Expands `border-radius` to its four corner longhands.
fn expand_border_radius(value: &str) -> Vec<Declaration> {
    let longhands = |values: [String; 4]| {
        CORNERS
            .iter()
            .zip(values)
            .map(|(corner, value)| Declaration {
                property: format!("border-{corner}-radius"),
                value,
            })
            .collect()
    };
    let trimmed = value.trim();
    if CSS_WIDE_KEYWORDS
        .iter()
        .any(|keyword| trimmed.eq_ignore_ascii_case(keyword))
    {
        return longhands([0; 4].map(|_| trimmed.to_owned()));
    }
    let (horizontal, vertical) = match trimmed.split_once('/') {
        Some((horizontal, vertical)) => (horizontal, Some(vertical)),
        None => (trimmed, None),
    };
    let horizontal = one_to_four(&split_components(horizontal));
    let vertical = vertical.map(|vertical| one_to_four(&split_components(vertical)));
    let values = match (horizontal, vertical) {
        (Some(horizontal), None) => horizontal.map(str::to_owned),
        (Some(horizontal), Some(Some(vertical))) => {
            let mut values = [0; 4].map(|_| String::new());
            for (index, value) in values.iter_mut().enumerate() {
                *value = format!("{} {}", horizontal[index], vertical[index]);
            }
            values
        }
        _ => {
            log::debug!("dropping invalid border-radius shorthand value `{value}`");
            return Vec::new();
        }
    };
    log::trace!("expanding border-radius shorthand `{value}`");
    longhands(values)
}

/// Splits a value into whitespace-separated components, keeping parenthesized
/// groups such as `calc(1px + 2px)` intact.
pub(crate) fn split_components(value: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0_usize;
    let mut start = None;
    for (index, character) in value.char_indices() {
        match character {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ => {}
        }
        if character.is_whitespace() && depth == 0 {
            if let Some(begin) = start.take() {
                parts.push(&value[begin..index]);
            }
        } else if start.is_none() {
            start = Some(index);
        }
    }
    if let Some(begin) = start {
        parts.push(&value[begin..]);
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expanded(property: &str, value: &str) -> Vec<(String, String)> {
        expand(&Declaration {
            property: property.into(),
            value: value.into(),
        })
        .into_iter()
        .map(|declaration| (declaration.property, declaration.value))
        .collect()
    }

    #[test]
    fn box_shorthands_follow_the_one_to_four_value_rule() {
        assert_eq!(
            expanded("margin", "1px 2px 3px"),
            [
                ("margin-top".into(), "1px".into()),
                ("margin-right".into(), "2px".into()),
                ("margin-bottom".into(), "3px".into()),
                ("margin-left".into(), "2px".into()),
            ]
        );
        assert_eq!(expanded("padding", "1px 2px 3px 4px 5px"), []);
        assert_eq!(
            expanded("inset", "0 auto"),
            [
                ("top".into(), "0".into()),
                ("right".into(), "auto".into()),
                ("bottom".into(), "0".into()),
                ("left".into(), "auto".into()),
            ]
        );
        assert_eq!(expanded("color", "red"), [("color".into(), "red".into())]);
    }

    #[test]
    fn webkit_legacy_aliases_map_to_standard_properties() {
        let one = |property: &str, value: &str| expanded(property, value);
        let pair = |p: &str, v: &str| vec![(p.to_owned(), v.to_owned())];
        assert_eq!(
            one("-webkit-margin-before", "4px"),
            pair("margin-block-start", "4px")
        );
        assert_eq!(
            one("-webkit-margin-after", "4px"),
            pair("margin-block-end", "4px")
        );
        assert_eq!(
            one("-webkit-margin-start", "4px"),
            pair("margin-inline-start", "4px")
        );
        assert_eq!(
            one("-webkit-margin-end", "4px"),
            pair("margin-inline-end", "4px")
        );
        assert_eq!(
            one("-webkit-padding-start", "4px"),
            pair("padding-inline-start", "4px")
        );
        assert_eq!(
            one("-webkit-border-before-width", "2px"),
            pair("border-block-start-width", "2px")
        );
        assert_eq!(
            one("-webkit-border-start-color", "red"),
            pair("border-inline-start-color", "red")
        );
        assert!(
            one("-webkit-border-end", "2px solid red")
                .iter()
                .all(|(p, _)| p.starts_with("border-inline-end-"))
        );
        assert_eq!(
            one("-webkit-background-clip", "text"),
            pair("background-clip", "text")
        );
        assert_eq!(
            one("-webkit-transition", "all 1s"),
            pair("transition", "all 1s")
        );
        assert_eq!(
            one("-webkit-transition-duration", "1s"),
            pair("transition-duration", "1s")
        );
        assert_eq!(
            one("-webkit-animation-name", "fade"),
            pair("animation-name", "fade")
        );
        assert_eq!(
            one("-webkit-mask-image", "none"),
            pair("mask-image", "none")
        );
        assert_eq!(
            one("-webkit-appearance", "none"),
            pair("appearance", "none")
        );
        assert_eq!(one("-webkit-line-clamp", "2"), pair("line-clamp", "2"));
        assert_eq!(
            one("-webkit-mask-composite", "source-over, xor"),
            pair("mask-composite", "add, exclude")
        );
        assert_eq!(
            one("-webkit-mask-composite", "source-in"),
            pair("mask-composite", "intersect")
        );
        assert_eq!(
            one("-webkit-mask-composite", "source-out"),
            pair("mask-composite", "subtract")
        );
        // No standard counterpart: kept as written.
        assert_eq!(
            one("-webkit-margin-before-collapse", "collapse"),
            pair("-webkit-margin-before-collapse", "collapse")
        );
    }

    #[test]
    fn css_wide_keywords_apply_to_every_longhand() {
        assert!(
            expanded("margin", "inherit")
                .iter()
                .all(|(_, value)| value == "inherit")
        );
        let radius = expanded("border-radius", "initial");
        assert_eq!(radius.len(), 4);
        assert!(radius.iter().all(|(_, value)| value == "initial"));
    }

    #[test]
    fn border_radius_expands_to_corner_longhands() {
        assert_eq!(
            expanded("border-radius", "3px"),
            [
                ("border-top-left-radius".into(), "3px".into()),
                ("border-top-right-radius".into(), "3px".into()),
                ("border-bottom-right-radius".into(), "3px".into()),
                ("border-bottom-left-radius".into(), "3px".into()),
            ]
        );
        assert_eq!(
            expanded("border-radius", "1px 2px 3px / 4px 5px"),
            [
                ("border-top-left-radius".into(), "1px 4px".into()),
                ("border-top-right-radius".into(), "2px 5px".into()),
                ("border-bottom-right-radius".into(), "3px 4px".into()),
                ("border-bottom-left-radius".into(), "2px 5px".into()),
            ]
        );
        assert_eq!(expanded("border-radius", "1px / "), []);
        assert_eq!(expanded("border-radius", "1px 2px 3px 4px 5px"), []);
    }

    #[test]
    fn flex_flow_expands_in_either_order_and_accepts_webkit_aliases() {
        let expected = vec![
            ("flex-direction".to_owned(), "column".to_owned()),
            ("flex-wrap".to_owned(), "wrap".to_owned()),
        ];
        assert_eq!(expanded("flex-flow", "column wrap"), expected);
        assert_eq!(expanded("-webkit-flex-flow", "wrap column"), expected);
        assert_eq!(
            expanded("flex-flow", "wrap-reverse"),
            [
                ("flex-direction".to_owned(), "row".to_owned()),
                ("flex-wrap".to_owned(), "wrap-reverse".to_owned())
            ]
        );
        assert!(expanded("flex-flow", "wrap wrap").is_empty());
        assert_eq!(
            expanded("-webkit-flex-wrap", "wrap"),
            [("flex-wrap".to_owned(), "wrap".to_owned())]
        );
    }

    #[test]
    fn webkit_flexbox_and_animation_aliases_normalize_to_standard_properties() {
        assert_eq!(
            expanded("-webkit-align-items", "center"),
            [("align-items".into(), "center".into())]
        );
        assert_eq!(
            expanded("-webkit-box-align", "start"),
            [("align-items".into(), "flex-start".into())]
        );
        assert_eq!(
            expanded("-webkit-box-pack", "justify"),
            [("justify-content".into(), "space-between".into())]
        );
        assert_eq!(
            expanded("-webkit-justify-content", "center"),
            [("justify-content".into(), "center".into())]
        );
        let animation = expanded("-webkit-animation", "fade 1s linear");
        assert_eq!(animation.len(), 8);
        assert_eq!(animation[0], ("animation-name".into(), "fade".into()));
    }

    #[test]
    fn logical_box_shorthands_expand_to_start_and_end() {
        assert_eq!(
            expanded("margin-block", "1px 2px"),
            [
                ("margin-block-start".into(), "1px".into()),
                ("margin-block-end".into(), "2px".into()),
            ]
        );
        assert_eq!(
            expanded("padding-inline", "3px"),
            [
                ("padding-inline-start".into(), "3px".into()),
                ("padding-inline-end".into(), "3px".into()),
            ]
        );
        assert_eq!(
            expanded("padding-block", "inherit"),
            [
                ("padding-block-start".into(), "inherit".into()),
                ("padding-block-end".into(), "inherit".into()),
            ]
        );
        assert_eq!(expanded("margin-inline", "1px 2px 3px"), []);
    }

    #[test]
    fn logical_border_shorthand_expands_to_logical_longhands() {
        assert_eq!(
            expanded("border-inline-end", "2px solid red"),
            [
                ("border-inline-end-width".into(), "2px".into()),
                ("border-inline-end-style".into(), "solid".into()),
                ("border-inline-end-color".into(), "red".into()),
            ]
        );
        assert_eq!(
            expanded("border-inline-end", "none"),
            [
                ("border-inline-end-width".into(), "medium".into()),
                ("border-inline-end-style".into(), "none".into()),
                ("border-inline-end-color".into(), "currentcolor".into()),
            ]
        );
    }

    #[test]
    fn supported_css_property_shorthands_expand_to_longhands() {
        assert_eq!(
            expanded("background", "url(image.png) center red"),
            [
                ("background-color".into(), "red".into()),
                ("background-image".into(), "url(image.png)".into()),
                ("background-position".into(), "center".into()),
                ("background-size".into(), "auto".into()),
                ("background-repeat".into(), "repeat".into()),
                ("background-origin".into(), "padding-box".into()),
                ("background-clip".into(), "border-box".into()),
            ]
        );
        assert_eq!(
            expanded("outline", "2px dashed blue"),
            [
                ("outline-width".into(), "2px".into()),
                ("outline-style".into(), "dashed".into()),
                ("outline-color".into(), "blue".into()),
            ]
        );
        assert_eq!(
            expanded("flex", "2"),
            [
                ("flex-grow".into(), "2".into()),
                ("flex-shrink".into(), "1".into()),
                ("flex-basis".into(), "0%".into()),
            ]
        );
        assert_eq!(
            expanded("text-decoration", "underline"),
            [("text-decoration-line".into(), "underline".into())]
        );
        assert_eq!(
            expanded("-webkit-box-flex", "2"),
            [("flex-grow".into(), "2".into())]
        );
        assert_eq!(
            expanded("-webkit-background-size", "10px 50%"),
            [("background-size".into(), "10px 50%".into())]
        );
        assert_eq!(
            expanded("-ms-transform", "rotate(45deg)"),
            [("transform".into(), "rotate(45deg)".into())]
        );
        assert_eq!(
            expanded("-webkit-transform", "scale(2)"),
            [("transform".into(), "scale(2)".into())]
        );
        assert_eq!(
            expanded("-webkit-transform-origin", "0 0"),
            [("transform-origin".into(), "0 0".into())]
        );
        assert_eq!(
            expanded("-ms-filter", "x"),
            [("-ms-filter".into(), "x".into())]
        );
        assert_eq!(
            expanded("overflow", "hidden auto"),
            [
                ("overflow-x".into(), "hidden".into()),
                ("overflow-y".into(), "auto".into()),
            ]
        );
        assert_eq!(
            expanded("-webkit-flex", "2"),
            [
                ("flex-grow".into(), "2".into()),
                ("flex-shrink".into(), "1".into()),
                ("flex-basis".into(), "0%".into()),
            ]
        );
    }
}

#[cfg(test)]
mod font_tests {
    use super::*;

    fn font(value: &str) -> Vec<(String, String)> {
        expand(&Declaration {
            property: "font".into(),
            value: value.into(),
        })
        .into_iter()
        .map(|declaration| (declaration.property, declaration.value))
        .collect()
    }

    fn get<'a>(expanded: &'a [(String, String)], property: &str) -> &'a str {
        &expanded
            .iter()
            .find(|(name, _)| name == property)
            .unwrap_or_else(|| panic!("{property} missing from {expanded:?}"))
            .1
    }

    #[test]
    fn font_shorthand_sets_every_component_and_resets_the_rest() {
        let full = font("italic small-caps bold 12px/1.5 \"Helvetica Neue\", Arial, sans-serif");
        assert_eq!(get(&full, "font-style"), "italic");
        assert_eq!(get(&full, "font-variant"), "small-caps");
        assert_eq!(get(&full, "font-weight"), "bold");
        assert_eq!(get(&full, "font-stretch"), "normal");
        assert_eq!(get(&full, "font-size"), "12px");
        assert_eq!(get(&full, "line-height"), "1.5");
        assert_eq!(
            get(&full, "font-family"),
            "\"Helvetica Neue\", Arial, sans-serif"
        );

        let minimal = font("2em serif");
        assert_eq!(minimal.len(), 7);
        assert_eq!(get(&minimal, "font-weight"), "normal");
        assert_eq!(get(&minimal, "line-height"), "normal");
        assert_eq!(get(&minimal, "font-size"), "2em");

        let spaced = font("600 large / 20px monospace");
        assert_eq!(get(&spaced, "font-weight"), "600");
        assert_eq!(get(&spaced, "font-size"), "large");
        assert_eq!(get(&spaced, "line-height"), "20px");

        assert_eq!(get(&font("inherit"), "font-family"), "inherit");
    }

    #[test]
    fn invalid_font_shorthands_are_dropped() {
        assert!(font("bold").is_empty());
        assert!(font("12px").is_empty());
        assert!(font("bold bold 12px serif").is_empty());
        assert!(font("caption").is_empty());
        assert!(font("\"Arial\" 12px").is_empty());
    }
}

#[cfg(test)]
mod border_tests {
    use super::*;

    fn expand_value(property: &str, value: &str) -> Vec<Declaration> {
        expand(&Declaration {
            property: property.into(),
            value: value.into(),
        })
    }

    #[test]
    fn borders_expand_before_cascade_and_reset_omitted_components() {
        let result = expand_value("border-left", "rgb(10, 20, 30) solid 2px");
        assert_eq!(result.len(), 3);
        assert_eq!(result[0].property, "border-left-width");
        assert_eq!(result[0].value, "2px");
        assert_eq!(result[2].value, "rgb(10, 20, 30)");
        let reset = expand_value("border", "solid");
        assert_eq!(reset.len(), 12);
        assert_eq!(reset[0].value, "medium");
        assert_eq!(reset[2].value, "currentcolor");
        assert!(expand_value("border", "solid dashed").is_empty());
        assert!(expand_value("border", "-2px solid").is_empty());
        assert!(expand_value("border", "2% solid").is_empty());
        assert_eq!(expand_value("border", "inherit")[11].value, "inherit");
        assert_eq!(expand_value("border-color", "red blue")[3].value, "blue");
    }

    #[test]
    fn border_shorthand_accepts_transparent_as_its_color() {
        let result = expand_value("border", "4px solid transparent");
        assert_eq!(result.len(), 12);
        assert_eq!(result[0].value, "4px");
        assert_eq!(result[1].value, "solid");
        assert_eq!(result[2].value, "transparent");
        assert_eq!(
            expand_value("border-bottom", "TRANSPARENT 1px solid")[2].value,
            "TRANSPARENT"
        );
    }
}
