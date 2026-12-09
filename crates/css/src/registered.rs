//! Registered custom properties (`@property`, CSS Properties and Values API 1).
//!
//! Supported: `syntax` (`*`, the data types `<length>`, `<number>`,
//! `<integer>`, `<percentage>`, `<length-percentage>`, `<color>`, `<angle>`,
//! `<time>`, `<resolution>`, `<url>`, `<image>`, `<string>`,
//! `<custom-ident>`, keyword alternatives joined by `|`, and the `+` / `#`
//! list multipliers), `inherits`, and `initial-value`. A registered property
//! that is unset takes its `initial-value`; when `inherits` is `false` it is
//! not copied from the parent; a value that does not match `syntax` after
//! `var()` substitution is replaced by the initial value.
//!
//! Limitations: computed values are kept as written (a registered
//! `<length>` of `2em` is not converted to pixels), registered properties
//! are not animatable, and `<transform-function>`, `<transform-list>` and
//! other less common data types accept any value.

use crate::stylesheet::{AtRule, Declaration, Stylesheet};
use crate::values::{parse_length, parse_number, parse_percentage};
use std::borrow::Cow;

/// One parsed syntax component such as `<length>+` or `auto`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Component {
    /// Data type name without brackets (`length`), or a keyword.
    name: String,
    /// Whether `name` is a `<data type>` rather than a keyword.
    is_type: bool,
    /// `+` space-separated list or `#` comma-separated list.
    multiplier: Option<char>,
}

/// A `@property` registration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Registration {
    name: String,
    /// `None` for the universal syntax `*`.
    syntax: Option<Vec<Component>>,
    inherits: bool,
    initial: Option<String>,
}

/// All custom property registrations of a document.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PropertyRegistry {
    registrations: Vec<Registration>,
}

fn parse_syntax(text: &str) -> Option<Option<Vec<Component>>> {
    let text = text.trim();
    let text = text
        .strip_prefix('\'')
        .and_then(|rest| rest.strip_suffix('\''))
        .or_else(|| {
            text.strip_prefix('"')
                .and_then(|rest| rest.strip_suffix('"'))
        })?
        .trim();
    if text == "*" {
        return Some(None);
    }
    let mut components = Vec::new();
    for part in text.split('|') {
        let part = part.trim();
        let (body, multiplier) = match part.chars().last()? {
            '+' => (&part[..part.len() - 1], Some('+')),
            '#' => (&part[..part.len() - 1], Some('#')),
            _ => (part, None),
        };
        let component = if let Some(name) = body
            .strip_prefix('<')
            .and_then(|rest| rest.strip_suffix('>'))
        {
            Component {
                name: name.to_ascii_lowercase(),
                is_type: true,
                multiplier,
            }
        } else {
            if multiplier.is_some()
                || body.is_empty()
                || !body
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                return None;
            }
            Component {
                name: body.to_owned(),
                is_type: false,
                multiplier: None,
            }
        };
        components.push(component);
    }
    (!components.is_empty()).then_some(Some(components))
}

fn unit_number(text: &str, units: &[&str]) -> bool {
    let lower = text.to_ascii_lowercase();
    units.iter().any(|unit| {
        lower
            .strip_suffix(unit)
            .is_some_and(|number| parse_number(number).is_some())
    })
}

fn matches_type(name: &str, value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    match name {
        "length" => {
            parse_length(value).is_some() || crate::values::resolve_length_function(value).is_some()
        }
        "number" => parse_number(value).is_some(),
        "integer" => parse_number(value).is_some() && value.parse::<i64>().is_ok(),
        "percentage" => parse_percentage(value).is_some(),
        "length-percentage" => parse_length(value).is_some() || parse_percentage(value).is_some(),
        "color" => crate::validate::valid_color(&lower),
        "angle" => unit_number(value, &["deg", "grad", "rad", "turn"]),
        "time" => unit_number(value, &["ms", "s"]),
        "resolution" => unit_number(value, &["dpi", "dpcm", "dppx", "x"]),
        "url" => lower.starts_with("url("),
        "image" => {
            lower.starts_with("url(")
                || lower.contains("gradient(")
                || lower.starts_with("image-set(")
        }
        "string" => {
            value.len() >= 2
                && ((value.starts_with('"') && value.ends_with('"'))
                    || (value.starts_with('\'') && value.ends_with('\'')))
        }
        "custom-ident" => {
            !value.is_empty()
                && !value.contains(char::is_whitespace)
                && !["initial", "inherit", "unset", "default"].contains(&lower.as_str())
                && value
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        }
        // Remaining data types are not validated.
        _ => true,
    }
}

fn matches_syntax(components: &[Component], value: &str) -> bool {
    let value = value.trim();
    components.iter().any(|component| {
        let single = |text: &str| {
            if component.is_type {
                matches_type(&component.name, text.trim())
            } else {
                text.trim().eq_ignore_ascii_case(&component.name)
            }
        };
        match component.multiplier {
            None => single(value),
            Some('+') => {
                let items: Vec<_> = value.split_ascii_whitespace().collect();
                !items.is_empty() && items.iter().all(|item| single(item))
            }
            Some(_) => value.split(',').all(single),
        }
    })
}

impl Registration {
    /// Builds a registration from the declarations of a `@property` block;
    /// `None` when it is invalid and must be ignored (CSS Properties and
    /// Values 1 §2.1).
    fn from_at_rule(rule: &AtRule) -> Option<Self> {
        let name = rule.prelude.trim();
        if !name.starts_with("--") || name.len() == 2 {
            return None;
        }
        let get = |property: &str| {
            rule.declarations
                .iter()
                .rev()
                .find(|declaration| declaration.property == property)
                .map(|declaration| declaration.value.trim())
        };
        let syntax = parse_syntax(get("syntax")?)?;
        let inherits = match get("inherits")?.to_ascii_lowercase().as_str() {
            "true" => true,
            "false" => false,
            _ => return None,
        };
        let initial = get("initial-value").map(str::to_owned);
        match (&syntax, &initial) {
            (Some(components), Some(initial)) if !matches_syntax(components, initial) => {
                return None;
            }
            (Some(_), None) => return None,
            _ => {}
        }
        Some(Self {
            name: name.to_owned(),
            syntax,
            inherits,
            initial,
        })
    }
}

impl PropertyRegistry {
    /// Collects every valid `@property` rule (at any nesting depth) of
    /// `stylesheets`; a later registration of the same name wins.
    pub(crate) fn new(stylesheets: &[Stylesheet]) -> Self {
        fn collect(at_rules: &[AtRule], out: &mut Vec<Registration>) {
            for rule in at_rules {
                if rule.name == "property"
                    && let Some(registration) = Registration::from_at_rule(rule)
                {
                    out.retain(|existing| existing.name != registration.name);
                    out.push(registration);
                }
                collect(&rule.at_rules, out);
            }
        }
        let mut registrations = Vec::new();
        for sheet in stylesheets {
            collect(&sheet.at_rules, &mut registrations);
        }
        Self { registrations }
    }

    /// `parent` without the registered properties that do not inherit.
    pub(crate) fn inheritable_parent<'p>(
        &self,
        parent: Option<&'p [Declaration]>,
    ) -> Option<Cow<'p, [Declaration]>> {
        let parent = parent?;
        let blocked = |declaration: &Declaration| {
            self.registrations.iter().any(|registration| {
                !registration.inherits && registration.name == declaration.property
            })
        };
        if self
            .registrations
            .iter()
            .all(|registration| registration.inherits)
            || !parent.iter().any(blocked)
        {
            return Some(Cow::Borrowed(parent));
        }
        Some(Cow::Owned(
            parent
                .iter()
                .filter(|declaration| !blocked(declaration))
                .cloned()
                .collect(),
        ))
    }

    /// Registered properties that need their `initial-value` because they
    /// are neither cascaded nor inherited: as `(name, value)` pairs, for the
    /// names `declared` does not contain.
    pub(crate) fn defaults(
        &self,
        has_parent: bool,
        declared: impl Fn(&str) -> bool,
    ) -> impl Iterator<Item = (&str, &str)> {
        self.registrations.iter().filter_map(move |registration| {
            let initial = registration.initial.as_deref()?;
            // An inheriting property of a non-root element already has the
            // parent's (initial or specified) value.
            if declared(&registration.name) || (registration.inherits && has_parent) {
                return None;
            }
            Some((registration.name.as_str(), initial))
        })
    }

    /// Replaces computed values that violate their registered syntax by the
    /// initial value (or drops them without one).
    pub(crate) fn validate(&self, declarations: &mut Vec<Declaration>) {
        for registration in &self.registrations {
            let Some(components) = &registration.syntax else {
                continue;
            };
            let Some(position) = declarations
                .iter()
                .position(|declaration| declaration.property == registration.name)
            else {
                continue;
            };
            if matches_syntax(components, &declarations[position].value) {
                continue;
            }
            match &registration.initial {
                Some(initial) => declarations[position].value = initial.clone(),
                None => {
                    declarations.remove(position);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_stylesheet;

    fn registry(css: &str) -> PropertyRegistry {
        PropertyRegistry::new(&[parse_stylesheet(css)])
    }

    #[test]
    fn registers_valid_rules_and_rejects_invalid_ones() {
        let registry = registry(
            "@property --a { syntax: '<length>'; inherits: false; initial-value: 4px }
             @property --b { syntax: '<length>'; inherits: true }
             @property --c { syntax: '*'; inherits: true }
             @property --d { syntax: '<color>'; inherits: true; initial-value: 5px }
             @property --e { syntax: '<number>'; initial-value: 1 }",
        );
        let names: Vec<_> = registry
            .registrations
            .iter()
            .map(|registration| registration.name.as_str())
            .collect();
        assert_eq!(names, ["--a", "--c"]);
    }

    #[test]
    fn matches_typed_values() {
        let syntax = |text| parse_syntax(text).unwrap().unwrap();
        assert!(matches_syntax(&syntax("'<length>'"), "10px"));
        assert!(!matches_syntax(&syntax("'<length>'"), "red"));
        assert!(matches_syntax(&syntax("'<number> | auto'"), "AUTO"));
        assert!(matches_syntax(&syntax("'<color>'"), "rgb(1, 2, 3)"));
        assert!(matches_syntax(&syntax("'<length>+'"), "1px 2px"));
        assert!(matches_syntax(&syntax("'<percentage>'"), "50%"));
        assert!(!matches_syntax(&syntax("'<integer>'"), "1.5"));
    }
}
