//! Precompiled style rules and the rule hash used to find match candidates.
//!
//! Testing every element against every rule costs `elements × rules` selector
//! matches, which is tens of millions for large sites. Like other engines, the
//! cascade instead files each rule under one key of its rightmost compound:
//! an ID, a class, an attribute name, or a tag name, falling back to a
//! "universal" list. An element only needs to be tested against the rules
//! filed under its own ID, classes, attribute names, and tag, plus the
//! universal ones, because a selector can only match an element its rightmost
//! compound matches.
//! Attribute-prefix selectors also use a byte trie to exclude unrelated
//! values before full matching. The trie folds ASCII case conservatively;
//! the matcher retains responsibility for exact case and namespace checks.
//!
//! Compiling also does once-per-rule work up front: selectors are parsed,
//! specificity is computed, `!important` is split off, and shorthands are
//! expanded to longhands.

use crate::animation;
use crate::computed::PseudoElement;
use crate::matching::compound_never_matches;
use crate::selector::{
    AttributeOperator, ComplexSelector, CompoundSelector, SimpleSelector, parse_selector_list,
};
use crate::shorthands;
use crate::specificity::complex_specificity;
use crate::stylesheet::{Declaration, Specificity, Stylesheet};
use crate::validate;
use html::ElementData;
use std::collections::HashMap;
use std::sync::Arc;

/// A longhand declaration ready for the cascade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CompiledDeclaration {
    /// Longhand property name.
    pub(crate) property: String,
    /// Specified value text without `!important`.
    pub(crate) value: String,
    /// Whether the declaration was marked `!important`.
    pub(crate) important: bool,
}

/// Splits `!important` from a declaration and expands shorthands.
pub(crate) fn compile_declarations(declarations: &[Declaration]) -> Vec<CompiledDeclaration> {
    let mut compiled = Vec::with_capacity(declarations.len());

    for declaration in declarations {
        let (value, important) = split_important(&declaration.value);

        let expanded = if declaration.property == "animation" {
            let animation = Declaration {
                property: declaration.property.clone(),
                value: value.to_owned(),
            };
            animation::expand_shorthand(&animation.value).unwrap_or_default()
        } else if important {
            shorthands::expand(&Declaration {
                property: declaration.property.clone(),
                value: value.to_owned(),
            })
        } else {
            shorthands::expand(declaration)
        };

        // Invalid values are dropped here, before the cascade, so that an
        // earlier declaration or lower-priority rule applies instead.
        compiled.extend(
            expanded
                .into_iter()
                .filter(|longhand| {
                    let valid = validate::is_valid_value(&longhand.property, &longhand.value);
                    if !valid {
                        log::debug!(
                            "dropping invalid {} value `{}`",
                            longhand.property,
                            longhand.value
                        );
                    }
                    valid
                })
                .map(|longhand| CompiledDeclaration {
                    property: longhand.property,
                    value: longhand.value,
                    important,
                }),
        );
    }

    compiled
}

/// Splits a trailing `!important` annotation from a declaration value.
fn split_important(value: &str) -> (&str, bool) {
    let trimmed = value.trim_end();
    let split = trimmed.len().saturating_sub("important".len());

    if trimmed.len() >= "important".len() && trimmed.is_char_boundary(split) {
        let (before, word) = trimmed.split_at(split);

        if word.eq_ignore_ascii_case("important")
            && let Some(rest) = before.trim_end().strip_suffix('!')
        {
            return (rest.trim_end(), true);
        }
    }

    (trimmed, false)
}

/// One complex selector of a stylesheet rule, with its declarations.
#[derive(Debug, Clone)]
pub(crate) struct CompiledRule {
    /// The parsed selector.
    pub(crate) selector: ComplexSelector,
    /// Specificity of `selector`.
    pub(crate) specificity: Specificity,
    /// Index of the source rule in [`Stylesheet::rules`] (source order).
    pub(crate) rule_index: usize,
    /// Expanded declarations, shared by rules split from one selector list.
    pub(crate) declarations: Arc<[CompiledDeclaration]>,
    /// The pseudo-element the rule styles, if any. `selector` then has the
    /// pseudo-element removed and matches the originating element.
    pub(crate) pseudo: Option<PseudoElement>,
    /// Index of the `@container` query set the rule is nested in; the rule
    /// only applies when those queries hold for the element.
    pub(crate) container: Option<usize>,
}

/// Splits a trailing `::before` / `::after` (or legacy `:before` /
/// `:after`) off the rightmost compound of `selector`.
///
/// Returns the selector for the originating element and the pseudo-element.
/// A pseudo-element anywhere else (`p::before span`) or followed by other
/// simple selectors (`p::before:hover`) is left in place, so the selector
/// still never matches.
fn split_pseudo_element(mut selector: ComplexSelector) -> (ComplexSelector, Option<PseudoElement>) {
    let Some(last) = selector.compounds.last_mut() else {
        return (selector, None);
    };
    let pseudo = match last.simples.last() {
        Some(SimpleSelector::Pseudo(pseudo)) if pseudo.argument.is_none() => {
            PseudoElement::from_name(&pseudo.name)
        }
        _ => None,
    };
    if pseudo.is_some() {
        last.simples.pop();
    }
    (selector, pseudo)
}

/// A stylesheet whose rules are ready for indexing.
#[derive(Debug, Default)]
pub(crate) struct CompiledSheet {
    pub(crate) rules: Vec<CompiledRule>,
}

impl CompiledSheet {
    /// Compiles the style rules of `sheet`. Rules whose selector is invalid,
    /// or can never match in this engine, are left out.
    pub(crate) fn compile(sheet: &Stylesheet) -> Self {
        Self::compile_tagged(sheet, &[])
    }

    /// Like [`Self::compile`]; `containers[i]` is the `@container` query set
    /// of `sheet.rules[i]` (rules beyond the slice have none).
    pub(crate) fn compile_tagged(sheet: &Stylesheet, containers: &[Option<usize>]) -> Self {
        let mut rules = Vec::with_capacity(sheet.rules.len());
        let mut previous: Option<(&[Declaration], Arc<[CompiledDeclaration]>)> = None;
        let mut skipped = 0_usize;

        for (rule_index, rule) in sheet.rules.iter().enumerate() {
            let list = match parse_selector_list(&rule.selector.0) {
                Ok(list) => list,
                Err(error) => {
                    log::debug!(
                        "skipping rule with invalid selector `{}`: {error}",
                        rule.selector.0
                    );
                    continue;
                }
            };

            let before = skipped;

            // Specificity is taken before a pseudo-element is split off, so
            // `p::before` keeps its type-selector weight for the pseudo-element.
            let selectors: Vec<(ComplexSelector, Specificity, Option<PseudoElement>)> = list
                .selectors
                .into_iter()
                .filter_map(|selector| {
                    let specificity = complex_specificity(&selector);
                    let (selector, pseudo) = split_pseudo_element(selector);
                    let never = selector.compounds.iter().any(compound_never_matches);

                    skipped += usize::from(never);
                    (!never).then_some((selector, specificity, pseudo))
                })
                .collect();

            if selectors.is_empty() {
                log::trace!(
                    "rule `{}` can never match ({} selectors skipped)",
                    rule.selector.0,
                    skipped - before
                );
                continue;
            }

            let declarations = match &previous {
                Some((source, compiled)) if *source == rule.declarations.as_slice() => {
                    Arc::clone(compiled)
                }
                _ => {
                    let compiled: Arc<[CompiledDeclaration]> =
                        compile_declarations(&rule.declarations).into();

                    previous = Some((rule.declarations.as_slice(), Arc::clone(&compiled)));

                    compiled
                }
            };

            for (selector, specificity, pseudo) in selectors {
                rules.push(CompiledRule {
                    specificity,
                    selector,
                    rule_index,
                    declarations: Arc::clone(&declarations),
                    pseudo,
                    container: containers.get(rule_index).copied().flatten(),
                });
            }
        }

        log::debug!(
            "compiled {} selectors; skipped {skipped} that can never match",
            rules.len()
        );

        Self { rules }
    }
}

/// A rule filed in the index, with its origin's cascade levels.
#[derive(Debug)]
pub(crate) struct IndexedRule {
    pub(crate) rule: CompiledRule,
    /// Position of the rule's stylesheet among all applied sheets.
    pub(crate) sheet_index: usize,
    /// Cascade level of the rule's normal declarations.
    pub(crate) normal_level: u8,
    /// Cascade level of the rule's `!important` declarations.
    pub(crate) important_level: u8,
}

/// The rule hash: compiled rules filed by a key of their rightmost compound.
#[derive(Debug, Default)]
pub(crate) struct RuleIndex {
    pub(crate) rules: Vec<IndexedRule>,
    by_id: HashMap<String, Vec<u32>>,
    by_class: HashMap<String, Vec<u32>>,
    by_attribute: HashMap<String, Vec<u32>>,
    by_attribute_prefix: HashMap<String, PrefixIndex>,
    by_tag: HashMap<String, Vec<u32>>,
    universal: Vec<u32>,
}

/// An arena trie avoids scanning every `[attr^=value]` rule for each element.
/// ASCII folding deliberately admits extra candidates: full matching still
/// enforces the selector's actual case and namespace semantics.
#[derive(Debug, Default)]
struct PrefixIndex {
    nodes: Vec<PrefixNode>,
}

#[derive(Debug, Default)]
struct PrefixNode {
    children: HashMap<u8, usize>,
    rules: Vec<u32>,
}

impl PrefixIndex {
    fn insert(&mut self, prefix: &str, rule: u32) {
        if self.nodes.is_empty() {
            self.nodes.push(PrefixNode::default());
        }
        let mut node = 0;
        for byte in prefix.bytes().map(|byte| byte.to_ascii_lowercase()) {
            node = match self.nodes[node].children.get(&byte) {
                Some(&next) => next,
                None => {
                    let next = self.nodes.len();
                    self.nodes.push(PrefixNode::default());
                    self.nodes[node].children.insert(byte, next);
                    next
                }
            };
        }
        self.nodes[node].rules.push(rule);
    }

    fn candidates(&self, value: &str, output: &mut Vec<u32>) {
        let mut node = 0;
        for byte in value.bytes().map(|byte| byte.to_ascii_lowercase()) {
            let Some(&next) = self.nodes[node].children.get(&byte) else {
                break;
            };
            node = next;
            output.extend_from_slice(&self.nodes[node].rules);
        }
    }
}

enum Key<'r> {
    Id(&'r str),
    Class(&'r str),
    Attribute(String),
    AttributePrefix(String, &'r str),
    Tag(String),
    Universal,
}

fn key_for(compound: &CompoundSelector) -> Key<'_> {
    let simples = &compound.simples;

    if let Some(id) = simples.iter().find_map(|simple| match simple {
        SimpleSelector::Id(id) => Some(id.as_str()),
        _ => None,
    }) {
        return Key::Id(id);
    }

    if let Some(class) = simples.iter().find_map(|simple| match simple {
        SimpleSelector::Class(class) => Some(class.as_str()),
        _ => None,
    }) {
        return Key::Class(class);
    }

    if let Some(attribute) = simples.iter().find_map(|simple| match simple {
        SimpleSelector::Attribute(attribute) => Some(attribute),
        _ => None,
    }) {
        let name = attribute.name.to_ascii_lowercase();
        if attribute.operator == Some(AttributeOperator::Prefix)
            && let Some(value) = attribute.value.as_deref().filter(|value| !value.is_empty())
        {
            return Key::AttributePrefix(name, value);
        }
        return Key::Attribute(name);
    }

    match &compound.type_selector {
        Some(type_selector) if type_selector.name != "*" => {
            Key::Tag(type_selector.name.to_ascii_lowercase())
        }
        _ => Key::Universal,
    }
}

impl RuleIndex {
    /// Files every rule of `sheet` under the given origin levels.
    pub(crate) fn add_sheet(
        &mut self,
        sheet: &CompiledSheet,
        sheet_index: usize,
        normal_level: u8,
        important_level: u8,
    ) {
        for rule in &sheet.rules {
            let position = u32::try_from(self.rules.len()).expect("fewer than 2^32 rules");

            let rightmost = rule
                .selector
                .compounds
                .last()
                .expect("parsed selectors have a compound");

            match key_for(rightmost) {
                Key::Id(id) => self.by_id.entry(id.to_owned()).or_default().push(position),
                Key::Class(class) => self
                    .by_class
                    .entry(class.to_owned())
                    .or_default()
                    .push(position),
                Key::Attribute(name) => self.by_attribute.entry(name).or_default().push(position),
                Key::AttributePrefix(name, prefix) => self
                    .by_attribute_prefix
                    .entry(name)
                    .or_default()
                    .insert(prefix, position),
                Key::Tag(tag) => self.by_tag.entry(tag).or_default().push(position),
                Key::Universal => self.universal.push(position),
            }

            self.rules.push(IndexedRule {
                rule: rule.clone(),
                sheet_index,
                normal_level,
                important_level,
            });
        }
    }

    /// Replaces `candidates` with the rules that might match `element`.
    ///
    /// Every rule whose selector matches `element` is included. Most of the
    /// included rules still need a full selector match.
    pub(crate) fn candidates(&self, element: &ElementData, candidates: &mut Vec<u32>) {
        candidates.clear();
        candidates.extend_from_slice(&self.universal);

        let mut seen_classes: Vec<&str> = Vec::new();

        for attribute in element.get_attributes() {
            let name = attribute.get_name().as_str();
            let value = attribute.get_value().as_str();

            match name {
                "id" => {
                    if let Some(rules) = self.by_id.get(value) {
                        candidates.extend_from_slice(rules);
                    }
                }

                "class" => {
                    for class in value.split_ascii_whitespace() {
                        if seen_classes.contains(&class) {
                            continue;
                        }

                        seen_classes.push(class);

                        if let Some(rules) = self.by_class.get(class) {
                            candidates.extend_from_slice(rules);
                        }
                    }
                }

                _ => {}
            }

            if let Some(rules) = self.by_attribute.get(name) {
                candidates.extend_from_slice(rules);
            }
            if let Some(prefixes) = self.by_attribute_prefix.get(name) {
                prefixes.candidates(value, candidates);
            }
        }

        let tag = element.get_name();

        let rules = if tag.bytes().any(|byte| byte.is_ascii_uppercase()) {
            self.by_tag.get(&tag.to_ascii_lowercase())
        } else {
            self.by_tag.get(tag.as_str())
        };

        if let Some(rules) = rules {
            candidates.extend_from_slice(rules);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_stylesheet;

    #[test]
    fn prefix_index_agrees_with_exhaustive_matching() {
        let sheet = parse_stylesheet(
            r#"[href^='/a'] { color:red }
               [href^='/ab'] { color:blue }
               [href^='/ABC' i] { color:green }
               [href^='/ABC' s] { color:purple }
               [href^=''] { color:orange }
               [href^='/é'] { color:yellow }
               [href] { margin:1px }
               [href$='z'] { padding:1px }
               [type^='TE'] { width:1px }
               a[href^='/a']::before { content:'x' }
               .link[href^='/a'] { height:1px }
               [*|href^='/a'] { border:0 }
               [href^='/a'][title] { opacity:0.5 }"#,
        );
        let compiled = CompiledSheet::compile(&sheet);
        let mut index = RuleIndex::default();
        index.add_sheet(&compiled, 1, 2, 4);
        let dom = html::parse_raw_html(
            "<a href='/abc' title=x class=link></a><a href='/ABCz'></a><a href='/éclair'></a><a href=''></a><a></a><input type=text><svg><a href='/abc'/></svg>",
        );
        let tree = crate::matching::ElementTree::new(&dom, crate::SelectorState::default());
        let mut candidates = Vec::new();
        for (node, entry) in dom.get_nodes().iter().enumerate() {
            let html::NodeKind::Element(element) = entry.get_kind() else {
                continue;
            };
            index.candidates(element, &mut candidates);
            let exhaustive: Vec<_> = index
                .rules
                .iter()
                .enumerate()
                .filter(|(_, rule)| tree.matches(&rule.rule.selector, node))
                .map(|(position, _)| position as u32)
                .collect();
            let mut actual: Vec<_> = candidates
                .iter()
                .copied()
                .filter(|position| {
                    tree.matches(&index.rules[*position as usize].rule.selector, node)
                })
                .collect();
            actual.sort_unstable();
            assert_eq!(actual, exhaustive);
        }
    }

    #[test]
    fn unrelated_prefixes_do_not_become_candidates() {
        let source: String = (0..1000)
            .map(|n| format!("[href^='/path/{n}/'] {{ color:red }}"))
            .collect();
        let compiled = CompiledSheet::compile(&parse_stylesheet(&source));
        let mut index = RuleIndex::default();
        index.add_sheet(&compiled, 1, 2, 4);
        let dom = html::parse_raw_html("<a href='/path/42/page'></a>");
        let mut candidates = Vec::new();
        for node in dom.get_nodes() {
            if let html::NodeKind::Element(element) = node.get_kind()
                && element.get_name() == "a"
            {
                index.candidates(element, &mut candidates);
                assert_eq!(candidates, [42]);
            }
        }
    }

    #[test]
    fn before_and_after_rules_are_kept_for_their_originating_element() {
        let sheet = parse_stylesheet(
            "p::before {a:b} p:after {a:b} ::before {a:b} p::before:hover {a:b} p::before span {a:b}",
        );
        let compiled = CompiledSheet::compile(&sheet);
        let pseudos: Vec<_> = compiled.rules.iter().map(|rule| rule.pseudo).collect();
        assert_eq!(
            pseudos,
            [
                Some(PseudoElement::Before),
                Some(PseudoElement::After),
                Some(PseudoElement::Before)
            ]
        );
        // `p::before` keeps the pseudo-element's specificity.
        assert_eq!(compiled.rules[0].specificity, Specificity(0, 0, 2));
        assert!(compiled.rules[0].selector.compounds[0].simples.is_empty());
    }
}
