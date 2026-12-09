//! Container queries (`@container`, CSS Containment 3).
//!
//! A container query needs the laid-out size of an ancestor, which the
//! cascade alone cannot know. The pragmatic loop this crate supports is:
//!
//! 1. style the document with [`crate::PreparedStyles::style`] (rules inside
//!    `@container` are skipped because no container sizes are known yet);
//! 2. lay it out, then collect each container's content-box size with
//!    `layout::container_sizes` into a [`ContainerSizes`];
//! 3. restyle with [`crate::PreparedStyles::style_with_containers`], which
//!    applies the `@container` rules whose query holds for the nearest
//!    matching container ancestor, and lay out again.
//!
//! Limitations: one resolution pass, so a container whose size depends on a
//! rule inside a container query settles after that pass only; size
//! containment is not applied (a container still sizes to its content);
//! `em`/`rem` in a query use a 16px font size; style queries
//! (`style(...)`) and container query length units (`cqw`) are unsupported,
//! and a query this module cannot parse never matches; the writing mode is
//! assumed horizontal, so inline size is width.

use crate::values::{LengthContext, parse_length};
use html::NodeID;
use std::collections::HashMap;

/// How a container establishes query containment (`container-type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerKind {
    /// `container-type: inline-size`: only the inline (width) axis can be
    /// queried.
    InlineSize,
    /// `container-type: size`: both axes can be queried.
    Size,
}

/// The query container of an element after layout.
#[derive(Debug, Clone, PartialEq)]
pub struct ContainerBox {
    /// Which axes can be queried.
    pub kind: ContainerKind,
    /// The names from `container-name`; empty for an unnamed container.
    pub names: Vec<String>,
    /// Content-box width in CSS pixels.
    pub width: f32,
    /// Content-box height in CSS pixels.
    pub height: f32,
}

/// The laid-out query containers of a document, keyed by element.
///
/// Built by the layout stage and handed to
/// [`crate::PreparedStyles::style_with_containers`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ContainerSizes {
    boxes: HashMap<NodeID, ContainerBox>,
}

impl ContainerSizes {
    /// Records the container established by `node`.
    pub fn insert(&mut self, node: NodeID, container: ContainerBox) {
        self.boxes.insert(node, container);
    }

    /// The container recorded for `node`, if it is one.
    pub fn get(&self, node: NodeID) -> Option<&ContainerBox> {
        self.boxes.get(&node)
    }

    /// Whether no element is a container.
    pub fn is_empty(&self) -> bool {
        self.boxes.is_empty()
    }
}

/// Parses a computed `container-type` into the kind it establishes; `None`
/// for `normal` and invalid values.
pub fn parse_container_type(value: &str) -> Option<ContainerKind> {
    match value.trim().to_ascii_lowercase().as_str() {
        "inline-size" => Some(ContainerKind::InlineSize),
        "size" => Some(ContainerKind::Size),
        _ => None,
    }
}

/// Parses a computed `container-name` into its names (`none` is empty).
pub fn parse_container_names(value: &str) -> Vec<String> {
    let value = value.trim();
    if value.eq_ignore_ascii_case("none") {
        return Vec::new();
    }
    value.split_ascii_whitespace().map(str::to_owned).collect()
}

/// A size feature of a container condition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Feature {
    Width,
    Height,
    AspectRatio,
    Orientation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Comparison {
    Equal,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
}

/// A parsed container condition.
#[derive(Debug, Clone, PartialEq)]
enum Condition {
    /// `feature op value`; `value` is pixels, a ratio, or 0/1 for
    /// `orientation` (portrait is 1).
    Compare(Feature, Comparison, f32),
    /// `(feature)`: whether the feature is nonzero.
    Boolean(Feature),
    And(Vec<Condition>),
    Or(Vec<Condition>),
    Not(Box<Condition>),
    /// Unparseable or unsupported (for example `style()`); never matches.
    Unknown,
}

/// One `@container [name] (condition)` query.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ContainerQuery {
    name: Option<String>,
    condition: Condition,
}

/// Splits `text` into top-level whitespace-separated tokens, keeping
/// parenthesized groups whole.
fn tokens(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut start) = (0usize, None);
    for (index, c) in text.char_indices() {
        match c {
            '(' => {
                depth += 1;
                start.get_or_insert(index);
            }
            ')' => depth = depth.saturating_sub(1),
            c if c.is_whitespace() && depth == 0 => {
                if let Some(begin) = start.take() {
                    out.push(&text[begin..index]);
                }
            }
            _ => {
                start.get_or_insert(index);
            }
        }
    }
    if let Some(begin) = start {
        out.push(&text[begin..]);
    }
    out
}

fn feature_named(name: &str) -> Option<Feature> {
    match name {
        "width" | "inline-size" => Some(Feature::Width),
        "height" | "block-size" => Some(Feature::Height),
        "aspect-ratio" => Some(Feature::AspectRatio),
        "orientation" => Some(Feature::Orientation),
        _ => None,
    }
}

fn parse_value(feature: Feature, text: &str) -> Option<f32> {
    let text = text.trim();
    match feature {
        Feature::Width | Feature::Height => {
            let context = LengthContext {
                font_size: 16.0,
                root_font_size: 16.0,
                viewport_width: 0.0,
                viewport_height: 0.0,
            };
            parse_length(text).map(|length| length.to_px(&context))
        }
        Feature::AspectRatio => match text.split_once('/') {
            Some((a, b)) => {
                let (a, b) = (a.trim().parse::<f32>().ok()?, b.trim().parse::<f32>().ok()?);
                (b != 0.0).then_some(a / b)
            }
            None => text.parse::<f32>().ok(),
        },
        Feature::Orientation => match text {
            "portrait" => Some(1.0),
            "landscape" => Some(0.0),
            _ => None,
        },
    }
}

fn comparison(op: &str) -> Option<Comparison> {
    Some(match op {
        "=" => Comparison::Equal,
        "<" => Comparison::Less,
        "<=" => Comparison::LessEqual,
        ">" => Comparison::Greater,
        ">=" => Comparison::GreaterEqual,
        _ => return None,
    })
}

fn flip(op: Comparison) -> Comparison {
    match op {
        Comparison::Less => Comparison::Greater,
        Comparison::LessEqual => Comparison::GreaterEqual,
        Comparison::Greater => Comparison::Less,
        Comparison::GreaterEqual => Comparison::LessEqual,
        Comparison::Equal => Comparison::Equal,
    }
}

/// Parses the inside of a parenthesized feature test.
fn parse_feature(inner: &str) -> Condition {
    let inner = inner.trim();
    // `min-width: 400px`, `max-height: 10em`, `orientation: portrait`.
    if let Some((name, value)) = inner.split_once(':') {
        let name = name.trim();
        let (name, op) = if let Some(rest) = name.strip_prefix("min-") {
            (rest, Comparison::GreaterEqual)
        } else if let Some(rest) = name.strip_prefix("max-") {
            (rest, Comparison::LessEqual)
        } else {
            (name, Comparison::Equal)
        };
        let Some(feature) = feature_named(name) else {
            return Condition::Unknown;
        };
        return match parse_value(feature, value) {
            Some(value) => Condition::Compare(feature, op, value),
            None => Condition::Unknown,
        };
    }
    // Range syntax: `width >= 400px`, `400px <= width <= 800px`.
    let mut words: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        if matches!(c, '<' | '>' | '=') {
            if !current.trim().is_empty() {
                words.push(current.trim().to_owned());
            }
            current.clear();
            let mut op = c.to_string();
            if chars.peek() == Some(&'=') && c != '=' {
                op.push('=');
                chars.next();
            }
            words.push(op);
        } else {
            current.push(c);
        }
    }
    if !current.trim().is_empty() {
        words.push(current.trim().to_owned());
    }
    match words.as_slice() {
        [name] => match feature_named(name) {
            Some(feature) => Condition::Boolean(feature),
            None => Condition::Unknown,
        },
        [a, op, b] => {
            if let (Some(feature), Some(op)) = (feature_named(a), comparison(op)) {
                match parse_value(feature, b) {
                    Some(value) => Condition::Compare(feature, op, value),
                    None => Condition::Unknown,
                }
            } else if let (Some(feature), Some(op)) = (feature_named(b), comparison(op)) {
                match parse_value(feature, a) {
                    Some(value) => Condition::Compare(feature, flip(op), value),
                    None => Condition::Unknown,
                }
            } else {
                Condition::Unknown
            }
        }
        [low, op1, name, op2, high] => {
            let (Some(feature), Some(op1), Some(op2)) =
                (feature_named(name), comparison(op1), comparison(op2))
            else {
                return Condition::Unknown;
            };
            match (parse_value(feature, low), parse_value(feature, high)) {
                (Some(low), Some(high)) => Condition::And(vec![
                    Condition::Compare(feature, flip(op1), low),
                    Condition::Compare(feature, op2, high),
                ]),
                _ => Condition::Unknown,
            }
        }
        _ => Condition::Unknown,
    }
}

fn parse_condition(text: &str) -> Condition {
    let parts = tokens(text.trim());
    if parts.is_empty() {
        return Condition::Unknown;
    }
    let operand = |part: &str| -> Condition {
        let part = part.trim();
        match part
            .strip_prefix('(')
            .and_then(|rest| rest.strip_suffix(')'))
        {
            Some(inner) => {
                let inner = inner.trim();
                // A parenthesized group is either nested conditions or a feature.
                let nested = inner.starts_with('(')
                    || inner.to_ascii_lowercase().starts_with("not ")
                    || (tokens(inner).iter().any(|t| matches!(*t, "and" | "or"))
                        && inner.contains('('));
                if nested {
                    parse_condition(inner)
                } else {
                    parse_feature(inner)
                }
            }
            None => Condition::Unknown,
        }
    };
    if parts[0] == "not" && parts.len() == 2 {
        return Condition::Not(Box::new(operand(parts[1])));
    }
    let mut operands = vec![operand(parts[0])];
    let mut joiner: Option<&str> = None;
    for pair in parts[1..].chunks(2) {
        let [word, part] = pair else {
            return Condition::Unknown;
        };
        if !matches!(*word, "and" | "or") || joiner.is_some_and(|j| j != *word) {
            return Condition::Unknown;
        }
        joiner = Some(word);
        operands.push(operand(part));
    }
    match joiner {
        None => operands.remove(0),
        Some("and") => Condition::And(operands),
        _ => Condition::Or(operands),
    }
}

impl ContainerQuery {
    /// Parses an `@container` prelude such as `sidebar (min-width: 400px)`.
    pub(crate) fn parse(prelude: &str) -> Self {
        let prelude = prelude.trim();
        let (name, condition) = match prelude.find('(') {
            Some(0) => (None, prelude),
            Some(split) => {
                let head = prelude[..split].trim();
                // `not (...)` has no name.
                if head.eq_ignore_ascii_case("not") {
                    (None, prelude)
                } else {
                    (Some(head.to_owned()), &prelude[split..])
                }
            }
            None => (None, ""),
        };
        Self {
            name: name.filter(|name| !name.is_empty()),
            condition: parse_condition(condition),
        }
    }

    fn matches(&self, container: &ContainerBox) -> bool {
        evaluate(&self.condition, container)
    }
}

fn compare(op: Comparison, left: f32, right: f32) -> bool {
    match op {
        Comparison::Equal => (left - right).abs() < 0.01,
        Comparison::Less => left < right,
        Comparison::LessEqual => left <= right + 0.01,
        Comparison::Greater => left > right,
        Comparison::GreaterEqual => left >= right - 0.01,
    }
}

fn evaluate(condition: &Condition, container: &ContainerBox) -> bool {
    let measure = |feature: Feature| -> Option<f32> {
        let size_axis = container.kind == ContainerKind::Size;
        match feature {
            Feature::Width => Some(container.width),
            Feature::Height => size_axis.then_some(container.height),
            Feature::AspectRatio => {
                (size_axis && container.height > 0.0).then(|| container.width / container.height)
            }
            Feature::Orientation => {
                size_axis.then(|| f32::from(u8::from(container.height >= container.width)))
            }
        }
    };
    match condition {
        Condition::Compare(feature, op, value) => {
            measure(*feature).is_some_and(|actual| compare(*op, actual, *value))
        }
        Condition::Boolean(feature) => measure(*feature).is_some_and(|actual| actual > 0.0),
        Condition::And(all) => all.iter().all(|part| evaluate(part, container)),
        Condition::Or(any) => any.iter().any(|part| evaluate(part, container)),
        Condition::Not(inner) => {
            !matches!(**inner, Condition::Unknown) && !evaluate(inner, container)
        }
        Condition::Unknown => false,
    }
}

/// Whether every query in `queries` holds for the nearest matching container
/// ancestor of `node` in `dom`.
pub(crate) fn queries_hold(
    queries: &[ContainerQuery],
    dom: &crate::Dom,
    node: usize,
    sizes: &ContainerSizes,
) -> bool {
    if sizes.is_empty() {
        return false;
    }
    let nodes = dom.get_nodes();
    queries.iter().all(|query| {
        let mut ancestor = nodes[node].get_parent();
        while let Some(parent) = ancestor {
            if let Some(container) = sizes.get(parent)
                && query
                    .name
                    .as_ref()
                    .is_none_or(|name| container.names.iter().any(|candidate| candidate == name))
            {
                return query.matches(container);
            }
            ancestor = nodes[parent.get()].get_parent();
        }
        false
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn holds(prelude: &str, width: f32, height: f32, kind: ContainerKind) -> bool {
        let container = ContainerBox {
            kind,
            names: vec!["card".into()],
            width,
            height,
        };
        ContainerQuery::parse(prelude).matches(&container)
    }

    #[test]
    fn size_queries_compare_against_the_container() {
        let size = ContainerKind::Size;
        assert!(holds("(min-width: 400px)", 400.0, 100.0, size));
        assert!(!holds("(min-width: 401px)", 400.0, 100.0, size));
        assert!(holds(
            "(width > 300px) and (height < 200px)",
            400.0,
            100.0,
            size
        ));
        assert!(holds("(200px <= width <= 500px)", 400.0, 100.0, size));
        assert!(holds("(max-width: 30em)", 400.0, 100.0, size));
        assert!(holds("not (min-width: 500px)", 400.0, 100.0, size));
        assert!(holds(
            "(min-width: 900px) or (orientation: landscape)",
            400.0,
            100.0,
            size
        ));
        assert!(holds("card (min-width: 1px)", 10.0, 10.0, size));
    }

    #[test]
    fn inline_size_containers_reject_block_axis_queries() {
        let inline = ContainerKind::InlineSize;
        assert!(holds("(min-width: 100px)", 400.0, 0.0, inline));
        assert!(!holds("(min-height: 0px)", 400.0, 50.0, inline));
        assert!(!holds("(garbage: 1)", 400.0, 50.0, inline));
    }
}
