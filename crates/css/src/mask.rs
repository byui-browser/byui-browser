//! The `mask` shorthand (CSS Masking 1 §6.4).

use crate::Declaration;
use crate::shorthands::CSS_WIDE_KEYWORDS;

/// The longhands `mask` sets, with their initial values.
const LONGHANDS: [(&str, &str); 6] = [
    ("mask-image", "none"),
    ("mask-position", "0% 0%"),
    ("mask-size", "auto"),
    ("mask-repeat", "repeat"),
    ("mask-origin", "border-box"),
    ("mask-composite", "add"),
];

/// Expands `mask` into `mask-image`, `mask-position`, `mask-size`,
/// `mask-repeat`, `mask-origin`, and `mask-composite`, resetting the omitted
/// ones. Each longhand gets one comma-separated entry per layer.
///
/// Limitations: `mask-clip` and `mask-mode` components are accepted but
/// dropped (masks always use their alpha channel and are not clipped to a
/// smaller box). An invalid value expands to nothing.
///
/// `mask-composite` is a per-layer list in this engine: the shorthand's
/// compositing keywords (`add`, `subtract`, `intersect`, `exclude`) are
/// written to it directly. Components of one kind need not be adjacent.
pub(crate) fn expand(value: &str) -> Vec<Declaration> {
    let value = value.trim();
    let wide = CSS_WIDE_KEYWORDS
        .iter()
        .any(|keyword| value.eq_ignore_ascii_case(keyword));
    let values: Vec<String> = if wide {
        vec![value.to_owned(); LONGHANDS.len()]
    } else if let Some(values) = components(value) {
        values.to_vec()
    } else {
        log::debug!("ignoring invalid mask value {value:?}");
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

/// The value of each of [`LONGHANDS`] for a comma-separated layer list.
fn components(value: &str) -> Option<[String; 6]> {
    let mut lists: [Vec<String>; 6] = Default::default();
    for layer in crate::background::layers(value) {
        if layer.is_empty() {
            return None;
        }
        let mut parts: [Vec<&str>; 6] = Default::default();
        let (mut slash, mut in_size) = (false, false);
        for token in layer {
            let lower = token.to_ascii_lowercase();
            if token == "/" {
                if slash || parts[1].is_empty() {
                    return None;
                }
                (slash, in_size) = (true, true);
                continue;
            }
            in_size = in_size && parts[2].len() < 2 && crate::background::is_size(&lower);
            if in_size {
                parts[2].push(token);
            } else if crate::background::is_image(&lower) {
                if !parts[0].is_empty() {
                    return None;
                }
                parts[0].push(token);
            } else if crate::background::is_position(&lower) {
                parts[1].push(token);
            } else if matches!(
                lower.as_str(),
                "repeat" | "no-repeat" | "repeat-x" | "repeat-y" | "space" | "round"
            ) {
                parts[3].push(token);
            } else if matches!(lower.as_str(), "border-box" | "padding-box" | "content-box") {
                if parts[4].is_empty() {
                    parts[4].push(token);
                }
            } else if matches!(lower.as_str(), "add" | "subtract" | "intersect" | "exclude") {
                parts[5].push(token);
            } else if !matches!(
                lower.as_str(),
                "alpha"
                    | "luminance"
                    | "match-source"
                    | "no-clip"
                    | "fill-box"
                    | "stroke-box"
                    | "view-box"
            ) {
                return None;
            }
        }
        if slash && parts[2].is_empty() {
            return None;
        }
        for ((list, part), (property, initial)) in lists.iter_mut().zip(parts).zip(&LONGHANDS) {
            if part.is_empty() {
                list.push((*initial).to_owned());
                continue;
            }
            let part = part.join(" ");
            let lower = part.to_ascii_lowercase();
            if matches!(*property, "mask-position" | "mask-size" | "mask-repeat")
                && !crate::background::is_valid_longhand(
                    &property.replace("mask-", "background-"),
                    &lower,
                )
            {
                return None;
            }
            list.push(part);
        }
    }
    Some(lists.map(|list| list.join(", ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(value: &str, property: &str) -> String {
        expand(value)
            .into_iter()
            .find(|declaration| declaration.property == property)
            .map(|declaration| declaration.value)
            .unwrap_or_default()
    }

    #[test]
    fn mask_shorthand_sets_each_layer_component() {
        let value =
            "linear-gradient(black, transparent) center / 10px 10px no-repeat subtract, url(a.png)";
        assert_eq!(
            get(value, "mask-image"),
            "linear-gradient(black, transparent), url(a.png)"
        );
        assert_eq!(get(value, "mask-position"), "center, 0% 0%");
        assert_eq!(get(value, "mask-size"), "10px 10px, auto");
        assert_eq!(get(value, "mask-repeat"), "no-repeat, repeat");
        assert_eq!(get(value, "mask-composite"), "subtract, add");
    }

    #[test]
    fn invalid_mask_values_expand_to_nothing() {
        assert!(expand("bogus").is_empty());
        assert!(expand("none none").is_empty());
        assert_eq!(get("inherit", "mask-image"), "inherit");
    }
}
