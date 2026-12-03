//! Cascade and inheritance.
//!
//! Selector matching lives in [`crate::matching`]; the rule hash that limits
//! which rules an element is tested against lives in [`crate::rule_index`].

use crate::animation::{ElementContext, KeyframesRegistry, apply_animations};
use crate::color::parse_color;
use crate::computed::{ComputedStyles, PseudoElement, computed_style};
use crate::matching::{ElementTree, SelectorState, attribute};
use crate::parser::parse_inline_style;
use crate::rule_index::{CompiledDeclaration, CompiledSheet, RuleIndex, compile_declarations};
use crate::stylesheet::{
    AtRule, Declaration, Dom, Rule, Selector, Specificity, StyleContext, Stylesheet,
};
use crate::user_agent::{user_agent_compiled, user_agent_stylesheet};
use crate::values;
use html::{NodeID, NodeKind};
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Cascade precedence for a declaration, compared lexicographically.
///
/// `level` orders origins and importance per CSS Cascade 4 §6.1: normal
/// user-agent < normal author < normal inline style < important author <
/// important inline style < important user-agent. The remaining fields are
/// specificity and then source order: stylesheet, rule, and declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct CascadePriority {
    level: u8,
    specificity: Specificity,
    sheet: usize,
    rule: usize,
    declaration: usize,
}

const USER_AGENT_NORMAL: u8 = 1;
const AUTHOR_NORMAL: u8 = 2;
const INLINE_NORMAL: u8 = 3;
const AUTHOR_IMPORTANT: u8 = 4;
const INLINE_IMPORTANT: u8 = 5;
const USER_AGENT_IMPORTANT: u8 = 6;

/// Counters from one cascade run, used for logging and regression tests.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CascadeStats {
    /// Elements styled.
    pub(crate) elements: usize,
    /// Selectors that matching rules could contribute, across all sheets.
    pub(crate) indexed_selectors: usize,
    /// Full selector matches attempted on candidate rules.
    pub(crate) selectors_checked: usize,
    /// Selector matches that succeeded.
    pub(crate) selectors_matched: usize,
    /// Longhand declarations that competed in the cascade.
    pub(crate) declarations_applied: usize,
}

/// Applies the bundled user-agent stylesheet, author stylesheets, inline
/// styles, and inheritance to an HTML document.
///
/// Declarations compete by origin and importance (`!important` is honored and
/// stripped from the value), then specificity, then source order. Shorthands
/// are expanded to longhands before they compete; see [`crate::shorthands::expand`].
/// The CSS-wide keywords `inherit`, `initial`, and `unset` are resolved;
/// `revert` and `revert-layer` are treated as `unset`.
///
/// Inherited properties receive the parent's computed value. Every element
/// gets a computed `font-size` in absolute CSS pixels (CSS Fonts 4 §2.5), so
/// descendants inherit an absolute size rather than re-resolving `em`. Other
/// values are passed through as specified text.
///
/// Selector support is described in [`crate::selector`] (syntax) and the
/// matcher: combinators, attribute selectors, and structural and logical
/// pseudo-classes match. `style_document` uses empty interaction state;
/// [`style_document_with_state`] accepts pointer and focus state. History
/// pseudo-classes never match. `::before` and `::after` rules are cascaded
/// separately and read through [`ComputedStyles::pseudo_declarations_for`];
/// other pseudo-elements never match. Conditional group
/// rules such as `@media` and nested CSS rules are expanded before matching.
///
/// CSS animations (`@keyframes` with `animation-*`) are sampled at the start
/// of the document timeline; use [`style_document_at`] to style a later
/// moment.
///
/// Cost: each stylesheet is compiled once per call, and each element is only
/// tested against rules filed under its ID, classes, attribute names, and tag
/// (plus rules with no such key), not against every rule.
pub fn style_document(dom: &Dom, stylesheets: &[Stylesheet]) -> ComputedStyles {
    style_document_with_context(dom, stylesheets, StyleContext::default())
}

/// Styles the document using viewport and media-environment information.
pub fn style_document_with_context(
    dom: &Dom,
    stylesheets: &[Stylesheet],
    context: StyleContext,
) -> ComputedStyles {
    style_document_with_stats_context(
        dom,
        stylesheets,
        SelectorState::default(),
        Duration::ZERO,
        context,
    )
    .0
}

/// Styles the document like [`style_document`], with CSS animations sampled
/// `time` after the origin of the document timeline.
///
/// Every animation starts at the timeline origin (plus its
/// `animation-delay`), so callers pass the time elapsed since the page was
/// first shown. Animated values override normal declarations but not
/// `!important` ones, and they are inherited like other computed values.
/// [`ComputedStyles::running_animations`] tells callers whether styling a
/// later moment could produce different styles. See [`crate::animation`]
/// for the supported features.
pub fn style_document_at(dom: &Dom, stylesheets: &[Stylesheet], time: Duration) -> ComputedStyles {
    style_document_with_state_at(dom, stylesheets, SelectorState::default(), time)
}

/// Applies CSS using the supplied pointer and focus state.
///
/// State node IDs must refer to `dom`. The default [`style_document`] entry
/// point matches no dynamic pseudo-classes. This initial implementation
/// supports `:hover`, `:active`, `:focus`, `:focus-within`, and keyboard-driven
/// `:focus-visible`. CSS animations are sampled at the start of the document
/// timeline; use [`style_document_with_state_at`] to style a later moment.
pub fn style_document_with_state(
    dom: &Dom,
    stylesheets: &[Stylesheet],
    state: SelectorState,
) -> ComputedStyles {
    style_document_with_state_at(dom, stylesheets, state, Duration::ZERO)
}

/// Styles the document with both pointer and focus `state` (as in
/// [`style_document_with_state`]) and CSS animations sampled `time` after the
/// origin of the document timeline (as in [`style_document_at`]).
pub fn style_document_with_state_at(
    dom: &Dom,
    stylesheets: &[Stylesheet],
    state: SelectorState,
    time: Duration,
) -> ComputedStyles {
    style_document_with_stats_context(dom, stylesheets, state, time, StyleContext::default()).0
}

/// Precompiled author stylesheets and memoized inline declarations for restyles.
///
/// The author sheets must match those passed to [`prepare_style_cache`].
/// Inline declarations are keyed by the current attribute text, so DOM edits
/// and node ID reuse require no invalidation. Computed values are resolved
/// anew on every pass.
pub struct StyleCache {
    author_sheets: Vec<CompiledSheet>,
    inline_styles: Mutex<InlineStyleCache>,
}

const MAX_INLINE_ENTRIES: usize = 512;
const MAX_INLINE_SOURCE_BYTES: usize = 2 * 1024;
const MAX_INLINE_PAYLOAD_BYTES: usize = 256 * 1024;

#[derive(Default)]
struct InlineStyleCache {
    entries: HashMap<Box<str>, Arc<[CompiledDeclaration]>>,
    payload_bytes: usize,
}

impl InlineStyleCache {
    fn get_or_compile(cache: &Mutex<Self>, source: &str) -> Arc<[CompiledDeclaration]> {
        let guard = cache.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(declarations) = guard.entries.get(source) {
            return Arc::clone(declarations);
        }
        drop(guard);

        // Keep parser and shorthand work outside the lock. Other restyles may
        // compile the same text concurrently, so look it up again before inserting.
        let declarations: Arc<[_]> = compile_declarations(&parse_inline_style(source)).into();
        let mut guard = cache.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(existing) = guard.entries.get(source) {
            return Arc::clone(existing);
        }
        // The byte budget covers the owned payload. Entry count also bounds the
        // hash table and Arc headers. Keep admitted entries for this cache's
        // lifetime and fall back to compiling new text when the budget is full.
        let bytes = source.len()
            + size_of_val(declarations.as_ref())
            + declarations
                .iter()
                .map(|declaration| declaration.property.capacity() + declaration.value.capacity())
                .sum::<usize>();
        if guard.entries.len() < MAX_INLINE_ENTRIES
            && bytes <= MAX_INLINE_PAYLOAD_BYTES - guard.payload_bytes
        {
            guard
                .entries
                .insert(source.into(), Arc::clone(&declarations));
            guard.payload_bytes += bytes;
        }
        declarations
    }
}

/// Compiles author stylesheets for reuse with [`style_document_with_cache`].
pub fn prepare_style_cache(stylesheets: &[Stylesheet]) -> StyleCache {
    let author_sheets = stylesheets
        .iter()
        .map(|sheet| expand_stylesheet(sheet, StyleContext::default()))
        .map(|sheet| CompiledSheet::compile(&sheet))
        .collect();
    StyleCache {
        author_sheets,
        inline_styles: Mutex::default(),
    }
}

/// Measurements from an isolated pass through the cascade's selector matcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectorMatchStats {
    /// Number of document elements visited.
    pub elements: usize,
    /// Number of indexed selectors, including user-agent selectors.
    pub indexed_selectors: usize,
    /// Number of candidate selectors tested across all elements.
    pub candidates_checked: usize,
    /// Number of successful checks, including matches for pseudo-elements.
    pub matches: usize,
    /// Elapsed wall-clock time for element traversal, candidate lookup, and matching.
    pub matching_time: Duration,
    /// Elapsed wall-clock time to build the rule index and element tree.
    /// May include lazy user-agent stylesheet initialization on the first call.
    pub setup_time: Duration,
}

/// Measures selector matching with precompiled author stylesheets and `state`.
///
/// Pass a cache from [`prepare_style_cache`] and use node IDs from `dom` in
/// `state`. The pass uses the same candidate lookup and selector matcher as
/// [`style_document_with_cache`]. It does not parse inline styles, apply
/// declarations, compute styles, or sample animations. Normal styling does
/// not run this diagnostic pass or take timings.
pub fn measure_selector_matching(
    dom: &Dom,
    cache: &StyleCache,
    state: SelectorState,
) -> SelectorMatchStats {
    let start = Instant::now();
    let index = build_rule_index(&cache.author_sheets);
    let tree = ElementTree::new(dom, state);
    let setup_time = start.elapsed();

    let start = Instant::now();
    let mut elements = 0;
    let mut candidates = Vec::new();
    let mut candidates_checked = 0;
    let mut matches = 0;
    for (node_index, node) in dom.get_nodes().iter().enumerate() {
        let NodeKind::Element(element) = node.get_kind() else {
            continue;
        };
        elements += 1;
        index.candidates(element, &mut candidates);
        candidates_checked += candidates.len();
        for &candidate in &candidates {
            let selector = &index.rules[candidate as usize].rule.selector;
            matches += usize::from(tree.matches(selector, node_index));
        }
    }

    SelectorMatchStats {
        elements,
        indexed_selectors: index.rules.len(),
        candidates_checked,
        matches,
        matching_time: start.elapsed(),
        setup_time,
    }
}

fn build_rule_index(author_sheets: &[CompiledSheet]) -> RuleIndex<'_> {
    let mut index = RuleIndex::default();
    index.add_sheet(
        user_agent_compiled(),
        0,
        USER_AGENT_NORMAL,
        USER_AGENT_IMPORTANT,
    );
    for (position, sheet) in author_sheets.iter().enumerate() {
        index.add_sheet(sheet, position + 1, AUTHOR_NORMAL, AUTHOR_IMPORTANT);
    }
    index
}

/// Applies styles using a previously prepared author stylesheet cache.
pub fn style_document_with_cache(
    dom: &Dom,
    stylesheets: &[Stylesheet],
    cache: &StyleCache,
    state: SelectorState,
    time: Duration,
) -> ComputedStyles {
    style_document_with_stats_context_and_cache(
        dom,
        stylesheets,
        state,
        time,
        StyleContext::default(),
        Some(cache),
    )
    .0
}

fn style_document_with_stats_context(
    dom: &Dom,
    stylesheets: &[Stylesheet],
    state: SelectorState,
    time: Duration,
    context: StyleContext,
) -> (ComputedStyles, CascadeStats) {
    style_document_with_stats_context_and_cache(dom, stylesheets, state, time, context, None)
}

fn style_document_with_stats_context_and_cache(
    dom: &Dom,
    stylesheets: &[Stylesheet],
    state: SelectorState,
    time: Duration,
    context: StyleContext,
    cache: Option<&StyleCache>,
) -> (ComputedStyles, CascadeStats) {
    log::debug!(
        "styling document: {} nodes, {} author stylesheets",
        dom.get_nodes().len(),
        stylesheets.len()
    );
    if log::log_enabled!(log::Level::Debug) {
        let ignored_at_rules = stylesheets
            .iter()
            .flat_map(|sheet| &sheet.at_rules)
            .filter(|rule| rule.keyframes.is_empty())
            .count();
        if ignored_at_rules > 0 {
            // Debug, not warn: the shell caches the rendered page but restyles
            // it on window resize and on page clicks (hit tests), so a warning
            // here would repeat on each of those.
            log::debug!(
                "{ignored_at_rules} at-rules in author stylesheets are not applied by the cascade"
            );
        }
    }

    let owned_author_sheets;
    let author_sheets: &[CompiledSheet] = match cache {
        Some(cache) => &cache.author_sheets,
        None => {
            owned_author_sheets = stylesheets
                .iter()
                .map(|sheet| expand_stylesheet(sheet, context))
                .map(|sheet| CompiledSheet::compile(&sheet))
                .collect::<Vec<_>>();
            &owned_author_sheets
        }
    };
    let index = build_rule_index(author_sheets);
    let keyframes = KeyframesRegistry::new(stylesheets);
    let time = time.as_secs_f64();
    let mut running_animations = 0;
    let tree = ElementTree::new(dom, state);
    let mut stats = CascadeStats {
        indexed_selectors: index.rules.len(),
        ..CascadeStats::default()
    };

    let mut computed: Vec<(NodeID, Vec<Declaration>)> = Vec::new();
    let mut pseudo: Vec<((NodeID, PseudoElement), Vec<Declaration>)> = Vec::new();
    let mut root_font_size = None;
    let mut candidates = Vec::new();
    let initial_color = initial_color_value();
    for (node_index, node) in dom.get_nodes().iter().enumerate() {
        let NodeKind::Element(element) = node.get_kind() else {
            continue;
        };
        stats.elements += 1;
        let parent = node
            .get_parent()
            .and_then(|parent| computed_style(&computed, parent));

        // Inline declarations must outlive `cascaded`, which borrows them.
        let cached_inline;
        let uncached_inline;
        let inline: &[CompiledDeclaration] = match attribute(element, "style") {
            Some(style) if !style.is_empty() => match cache {
                Some(cache) if style.len() <= MAX_INLINE_SOURCE_BYTES => {
                    cached_inline = InlineStyleCache::get_or_compile(&cache.inline_styles, style);
                    &cached_inline
                }
                _ => {
                    uncached_inline = compile_declarations(&parse_inline_style(style));
                    &uncached_inline
                }
            },
            _ => &[],
        };

        let mut cascaded = HashMap::<&str, (CascadePriority, &str)>::new();
        let mut before = HashMap::<&str, (CascadePriority, &str)>::new();
        let mut after = HashMap::<&str, (CascadePriority, &str)>::new();
        index.candidates(element, &mut candidates);
        for &candidate in &candidates {
            let indexed = &index.rules[candidate as usize];
            stats.selectors_checked += 1;
            if !tree.matches(&indexed.rule.selector, node_index) {
                continue;
            }
            stats.selectors_matched += 1;
            log::trace!(
                "rule {} of sheet {} matches node {node_index} (pseudo-element {:?})",
                indexed.rule.rule_index,
                indexed.sheet_index,
                indexed.rule.pseudo
            );
            let target = match indexed.rule.pseudo {
                None => &mut cascaded,
                Some(PseudoElement::Before) => &mut before,
                Some(PseudoElement::After) => &mut after,
            };
            for (position, declaration) in indexed.rule.declarations.iter().enumerate() {
                let level = if declaration.important {
                    indexed.important_level
                } else {
                    indexed.normal_level
                };
                stats.declarations_applied += 1;
                apply(
                    target,
                    declaration,
                    CascadePriority {
                        level,
                        specificity: indexed.rule.specificity,
                        sheet: indexed.sheet_index,
                        rule: indexed.rule.rule_index,
                        declaration: position,
                    },
                );
            }
        }
        for (position, declaration) in inline.iter().enumerate() {
            let level = if declaration.important {
                INLINE_IMPORTANT
            } else {
                INLINE_NORMAL
            };
            stats.declarations_applied += 1;
            apply(
                &mut cascaded,
                declaration,
                CascadePriority {
                    level,
                    specificity: Specificity(0, 0, 0),
                    sheet: 0,
                    rule: 0,
                    declaration: position,
                },
            );
        }

        // Animations do not override `!important` declarations.
        let important: Vec<&str> = cascaded
            .iter()
            .filter(|(_, (priority, _))| priority.level >= AUTHOR_IMPORTANT)
            .map(|(property, _)| *property)
            .collect();
        let parent_declarations = parent.map(Vec::as_slice);
        let root_size = root_font_size.unwrap_or(values::MEDIUM_FONT_SIZE);
        let (declarations, font_size) = compute(
            parent_declarations,
            cascaded,
            &initial_color,
            root_size,
            context,
            |properties, parent_font_size| {
                running_animations += apply_animations(
                    &keyframes,
                    properties,
                    time,
                    &ElementContext {
                        parent: parent_declarations,
                        parent_font_size,
                        // Before the root's own font size is known, `rem` in the
                        // root's animations uses the parent size, as for `em`.
                        root_font_size: root_font_size.unwrap_or(parent_font_size),
                        important: &important,
                    },
                );
            },
        );
        if root_font_size.is_none() {
            root_font_size = Some(font_size);
        }
        // A pseudo-element inherits from its originating element.
        let root_size = root_font_size.unwrap_or(values::MEDIUM_FONT_SIZE);
        for (which, declared) in [
            (PseudoElement::Before, before),
            (PseudoElement::After, after),
        ] {
            if declared.is_empty() {
                continue;
            }
            // Animations on pseudo-elements are not supported yet.
            let (pseudo_declarations, _) = compute(
                Some(&declarations),
                declared,
                &initial_color,
                root_size,
                context,
                |_, _| {},
            );
            pseudo.push(((NodeID::new(node_index), which), pseudo_declarations));
        }
        computed.push((NodeID::new(node_index), declarations));
    }
    log::debug!(
        "styled document: {} elements, {} indexed selectors, {} selector checks ({} matched), \
         {} longhand declarations considered, {running_animations} running animations",
        stats.elements,
        stats.indexed_selectors,
        stats.selectors_checked,
        stats.selectors_matched,
        stats.declarations_applied
    );
    (
        ComputedStyles::new(computed, pseudo, running_animations),
        stats,
    )
}

fn expand_stylesheet(sheet: &Stylesheet, context: StyleContext) -> Stylesheet {
    let mut expanded = Stylesheet {
        source: sheet.source.clone(),
        rules: Vec::new(),
        at_rules: Vec::new(),
        errors: sheet.errors.clone(),
    };
    for rule in &sheet.rules {
        expand_rule(rule, None, &mut expanded.rules, context);
    }
    for at_rule in &sheet.at_rules {
        if at_rule_applies(at_rule, context) {
            expand_at_rule(at_rule, None, &mut expanded.rules, context);
        }
    }
    expanded
}

fn expand_at_rule(
    at_rule: &AtRule,
    parent: Option<&str>,
    output: &mut Vec<Rule>,
    context: StyleContext,
) {
    for rule in &at_rule.rules {
        expand_rule(rule, parent, output, context);
    }
    for nested in &at_rule.at_rules {
        if at_rule_applies(nested, context) {
            expand_at_rule(nested, parent, output, context);
        }
    }
}

fn expand_rule(rule: &Rule, parent: Option<&str>, output: &mut Vec<Rule>, context: StyleContext) {
    let selector = match parent {
        Some(parent) if rule.selector.0.contains('&') => rule.selector.0.replace('&', parent),
        Some(parent) => format!("{parent} {}", rule.selector.0.trim()),
        None => rule.selector.0.trim().to_owned(),
    };
    output.push(Rule {
        selector: Selector(selector.clone()),
        declarations: rule.declarations.clone(),
        nested_rules: Vec::new(),
        nested_at_rules: Vec::new(),
    });
    for child in &rule.nested_rules {
        expand_rule(child, Some(&selector), output, context);
    }
    for at_rule in &rule.nested_at_rules {
        if at_rule_applies(at_rule, context) {
            expand_at_rule(at_rule, Some(&selector), output, context);
        }
    }
}

fn at_rule_applies(at_rule: &AtRule, context: StyleContext) -> bool {
    match at_rule.name.as_str() {
        "media" => media_applies(&at_rule.prelude, context),
        "supports" => supports_applies(&at_rule.prelude),
        "layer" | "starting-style" => true,
        // These require layout, container, URL, or document state not owned
        // by the CSS crate's current public API.
        "container" | "scope" | "document" | "-moz-document" => false,
        // @keyframes and descriptor rules do not contribute selectors.
        "keyframes" | "-webkit-keyframes" | "-moz-keyframes" | "font-face" | "page"
        | "property" | "counter-style" => false,
        _ => false,
    }
}

/// Evaluates the declaration conditions supported by `@supports`.
///
/// This intentionally implements the declaration-condition subset that can be
/// answered by the CSS crate without layout or document state. Unknown
/// properties and values return false, which prevents a page from enabling a
/// fallback rule based on a feature the engine does not understand.
fn supports_applies(prelude: &str) -> bool {
    let prelude = prelude.trim();
    if let Some(parts) = split_top_level_operator(prelude, "or") {
        return parts.into_iter().any(supports_applies);
    }
    if let Some(parts) = split_top_level_operator(prelude, "and") {
        return parts.into_iter().all(supports_applies);
    }
    if let Some(rest) = prelude.strip_prefix("not ") {
        return !supports_applies(rest);
    }

    let Some(condition) = strip_outer_parentheses(prelude) else {
        return false;
    };
    let Some((property, value)) = condition.split_once(':') else {
        return false;
    };
    supports_declaration(property.trim(), value.trim())
}

fn supports_declaration(property: &str, value: &str) -> bool {
    let property = property.to_ascii_lowercase();
    if value.is_empty() || !SUPPORTED_PROPERTIES.contains(&property.as_str()) {
        return false;
    }

    match property.as_str() {
        "display" => matches!(
            value.to_ascii_lowercase().as_str(),
            "none"
                | "contents"
                | "inline"
                | "block"
                | "inline-block"
                | "flow-root"
                | "flex"
                | "inline-flex"
                | "table"
                | "inline-table"
                | "table-row-group"
                | "table-header-group"
                | "table-footer-group"
                | "table-row"
                | "table-cell"
                | "table-column-group"
                | "table-column"
                | "table-caption"
                | "list-item"
        ),
        "color" | "background-color" | "border-color" | "outline-color" => {
            parse_color(value).is_some() || value.eq_ignore_ascii_case("currentcolor")
        }
        _ => true,
    }
}

const SUPPORTED_PROPERTIES: &[&str] = &[
    "align-content",
    "align-items",
    "align-self",
    "animation",
    "animation-delay",
    "animation-direction",
    "animation-duration",
    "animation-fill-mode",
    "animation-iteration-count",
    "animation-name",
    "animation-play-state",
    "animation-timing-function",
    "background",
    "background-color",
    "border",
    "border-color",
    "border-radius",
    "border-style",
    "border-width",
    "bottom",
    "box-shadow",
    "box-sizing",
    "color",
    "content",
    "cursor",
    "display",
    "flex",
    "flex-basis",
    "flex-direction",
    "flex-grow",
    "flex-shrink",
    "flex-wrap",
    "float",
    "font",
    "font-family",
    "font-size",
    "font-style",
    "font-weight",
    "gap",
    "height",
    "justify-content",
    "left",
    "line-height",
    "margin",
    "max-height",
    "max-width",
    "min-height",
    "min-width",
    "opacity",
    "order",
    "outline",
    "overflow",
    "padding",
    "position",
    "right",
    "text-align",
    "text-decoration",
    "text-overflow",
    "text-transform",
    "top",
    "transform",
    "transform-origin",
    "user-select",
    "visibility",
    "white-space",
    "width",
    "word-break",
    "writing-mode",
    "z-index",
];

fn strip_outer_parentheses(input: &str) -> Option<&str> {
    let input = input.trim();
    if !input.starts_with('(') || !input.ends_with(')') {
        return None;
    }
    let mut depth = 0;
    for (index, character) in input.char_indices() {
        match character {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 && index != input.len() - 1 {
                    return None;
                }
            }
            _ => {}
        }
    }
    (depth == 0).then(|| &input[1..input.len() - 1])
}

fn split_top_level_operator<'a>(input: &'a str, operator: &str) -> Option<Vec<&'a str>> {
    let needle = format!(" {operator} ");
    let mut depth = 0;
    let mut pieces = Vec::new();
    let mut start = 0;
    let mut index = 0;
    while index < input.len() {
        let character = input[index..].chars().next()?;
        match character {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ if depth == 0 && input[index..].starts_with(&needle) => {
                pieces.push(input[start..index].trim());
                index += needle.len();
                start = index;
                continue;
            }
            _ => {}
        }
        index += character.len_utf8();
    }
    if pieces.is_empty() {
        None
    } else {
        pieces.push(input[start..].trim());
        Some(pieces)
    }
}

fn media_applies(prelude: &str, context: StyleContext) -> bool {
    prelude.split(',').any(|query| {
        let query = query.trim();
        if query.is_empty() {
            return false;
        }
        let lower = query.to_ascii_lowercase();
        let (negated, query) = lower
            .strip_prefix("not ")
            .map_or((false, lower.as_str()), |q| (true, q));
        let mut ok = true;
        for token in media_query_tokens(query) {
            if token == "and" || token == "only" {
                continue;
            }
            if !token.starts_with('(') {
                ok &= match token.as_str() {
                    "all" => true,
                    "screen" => context.screen,
                    "print" => !context.screen,
                    _ => false,
                };
            } else {
                ok &= media_feature_applies(&token, context);
            }
        }
        if negated { !ok } else { ok }
    })
}

fn media_query_tokens(query: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut depth = 0usize;
    let mut start = None;
    for (index, character) in query.char_indices() {
        if character == '(' {
            depth += 1;
            if start.is_none() {
                start = Some(index);
            }
        }
        if character == ')' {
            depth = depth.saturating_sub(1);
        }
        if depth == 0 && character.is_ascii_whitespace() {
            if let Some(begin) = start.take() {
                tokens.push(query[begin..index].to_owned());
            }
        } else if start.is_none() {
            start = Some(index);
        }
    }
    if let Some(begin) = start {
        tokens.push(query[begin..].to_owned());
    }
    tokens
}

fn media_feature_applies(token: &str, context: StyleContext) -> bool {
    let feature = token.trim_matches(|c| c == '(' || c == ')').trim();
    let Some((name, value)) = feature.split_once(':') else {
        return false;
    };
    let name = name.trim();
    let value = value.trim();
    let actual = match name {
        "width" | "min-width" | "max-width" => context.viewport_width,
        "height" | "min-height" | "max-height" => context.viewport_height,
        _ => return false,
    };
    let wanted = if let Some(length) = values::parse_length(value) {
        length.to_px(&values::LengthContext {
            font_size: values::MEDIUM_FONT_SIZE,
            root_font_size: values::MEDIUM_FONT_SIZE,
            viewport_width: context.viewport_width,
            viewport_height: context.viewport_height,
        })
    } else {
        return false;
    };
    match name {
        "min-width" | "min-height" => actual >= wanted,
        "max-width" | "max-height" => actual <= wanted,
        "width" | "height" => (actual - wanted).abs() < 0.001,
        _ => false,
    }
}

/// Every physical property a logical property or alias can map to, so mapped names
/// can borrow `'static` strings in the cascade map.
const PHYSICAL_PROPERTIES: &[&str] = &[
    "margin-top",
    "margin-right",
    "margin-bottom",
    "margin-left",
    "padding-top",
    "padding-right",
    "padding-bottom",
    "padding-left",
    "border-top-color",
    "border-right-color",
    "border-bottom-color",
    "border-left-color",
    "border-top-style",
    "border-right-style",
    "border-bottom-style",
    "border-left-style",
    "border-top-width",
    "border-right-width",
    "border-bottom-width",
    "border-left-width",
    "width",
    "height",
    "min-width",
    "min-height",
    "max-width",
    "max-height",
    "user-select",
];

/// The physical property a logical property (CSS Logical Properties 1)
/// stands for under `writing_mode` and `direction: rtl`, or `None` when
/// `property` is not a supported logical property.
///
/// Supported: `{margin,padding}-{block,inline}-{start,end}`,
/// `border-{block,inline}-{start,end}-{color,style,width}`, and
/// `{,min-,max-}{inline,block}-size`. The cascade maps axes this way, but
/// layout itself only lays text out horizontally.
fn logical_to_physical(property: &str, writing_mode: &str, rtl: bool) -> Option<String> {
    let vertical = writing_mode.starts_with("vertical") || writing_mode.starts_with("sideways");
    if let Some(prefix) = property
        .strip_suffix("inline-size")
        .or_else(|| property.strip_suffix("block-size"))
    {
        if !matches!(prefix, "" | "min-" | "max-") {
            return None;
        }
        let inline = property.ends_with("inline-size");
        let dimension = if inline != vertical {
            "width"
        } else {
            "height"
        };
        return Some(format!("{prefix}{dimension}"));
    }
    let (head, rest) = ["margin-", "padding-", "border-"]
        .into_iter()
        .find_map(|head| property.strip_prefix(head).map(|rest| (head, rest)))?;
    let (axis, rest) = rest.split_once('-')?;
    let (edge, tail) = match rest.split_once('-') {
        Some((edge, tail)) => (edge, Some(tail)),
        None => (rest, None),
    };
    let start = match edge {
        "start" => true,
        "end" => false,
        _ => return None,
    };
    match (head, tail) {
        ("border-", Some("color" | "style" | "width")) | ("margin-" | "padding-", None) => {}
        _ => return None,
    }
    let side = match (axis, vertical) {
        ("block", false) => ["top", "bottom"][usize::from(!start)],
        ("block", true) => {
            // `vertical-lr` and `sideways-lr` stack lines left to right.
            let left_first = writing_mode.ends_with("-lr");
            if start == left_first { "left" } else { "right" }
        }
        ("inline", false) => {
            if start != rtl {
                "left"
            } else {
                "right"
            }
        }
        ("inline", true) => {
            // `sideways-lr` runs text bottom to top.
            let top_first = writing_mode != "sideways-lr";
            if (start != rtl) == top_first {
                "top"
            } else {
                "bottom"
            }
        }
        _ => return None,
    };
    Some(match tail {
        Some(tail) => format!("{head}{side}-{tail}"),
        None => format!("{head}{side}"),
    })
}

/// Resolves one element's or pseudo-element's cascaded values against its
/// parent's computed declarations.
///
/// Applies inheritance, the CSS-wide keywords, the initial `color`, and an
/// absolute `font-size`. `animate` runs after inheritance and before
/// `font-size` is resolved, with the parent's font size, so animated values
/// take part in the result. Returns the declarations sorted by property, and
/// the computed font size in CSS pixels.
fn compute(
    parent: Option<&[Declaration]>,
    mut cascaded: HashMap<&str, (CascadePriority, &str)>,
    initial_color: &str,
    root_font_size: f32,
    context: StyleContext,
    animate: impl FnOnce(&mut BTreeMap<String, String>, f32),
) -> (Vec<Declaration>, f32) {
    let parent_value = |property: &str| {
        parent.and_then(|declarations| {
            declarations
                .iter()
                .find(|declaration| declaration.property == property)
                .map(|declaration| declaration.value.as_str())
        })
    };
    // Logical and physical aliases compete using the original cascade priority.
    // Writing modes map axes here; vertical text layout remains unsupported.
    let axis_value = |name: &str, initial: &str| match cascaded.get(name).map(|(_, v)| v.trim()) {
        Some("inherit" | "unset") | None => parent_value(name).unwrap_or(initial).to_owned(),
        Some("initial" | "revert" | "revert-layer") => initial.to_owned(),
        Some(value) => value.to_ascii_lowercase(),
    };
    let rtl = axis_value("direction", "ltr") == "rtl";
    let writing_mode = axis_value("writing-mode", "horizontal-tb");
    let mut mapped = Vec::new();
    for logical in cascaded.keys() {
        if let Some(physical) = logical_to_physical(logical, &writing_mode, rtl) {
            mapped.push((*logical, physical));
        } else if *logical == "-webkit-user-select" {
            mapped.push((*logical, "user-select".to_owned()));
        }
    }
    // Apply in a fixed order so equal priorities resolve deterministically.
    mapped.sort_unstable();
    for (logical, physical) in mapped {
        let Some(physical) = PHYSICAL_PROPERTIES.iter().copied().find(|n| *n == physical) else {
            continue;
        };
        let Some(candidate) = cascaded.remove(logical) else {
            continue;
        };
        if cascaded
            .get(physical)
            .is_none_or(|existing| candidate.0 >= existing.0)
        {
            cascaded.insert(physical, candidate);
        }
    }
    let mut properties = BTreeMap::<String, String>::new();
    if let Some(parent) = parent {
        for declaration in parent {
            if is_inherited_property(&declaration.property)
                || declaration.property.starts_with("--")
            {
                properties.insert(declaration.property.clone(), declaration.value.clone());
            }
        }
    }
    properties
        .entry("color".to_owned())
        .or_insert_with(|| initial_color.to_owned());
    for (property, (_, value)) in cascaded {
        let keyword = value.trim();
        let inherit = if keyword.eq_ignore_ascii_case("inherit") {
            true
        } else if ["unset", "revert", "revert-layer"]
            .iter()
            .any(|word| keyword.eq_ignore_ascii_case(word))
        {
            is_inherited_property(property)
        } else if keyword.eq_ignore_ascii_case("initial") {
            false
        } else {
            properties.insert(property.to_owned(), value.to_owned());
            continue;
        };
        match parent_value(property).filter(|_| inherit) {
            Some(inherited) => {
                properties.insert(property.to_owned(), inherited.to_owned());
            }
            None if property == "color" => {
                properties.insert(property.to_owned(), initial_color.to_owned());
            }
            None => {
                properties.remove(property);
            }
        }
    }

    resolve_computed_values(&mut properties);

    let parent_font_size = parent_value("font-size")
        .and_then(|value| {
            values::compute_font_size_with_context(
                value,
                values::MEDIUM_FONT_SIZE,
                values::MEDIUM_FONT_SIZE,
                context.viewport_width,
                context.viewport_height,
            )
        })
        .unwrap_or(values::MEDIUM_FONT_SIZE);
    animate(&mut properties, parent_font_size);
    let font_size = properties
        .get("font-size")
        .and_then(|value| {
            values::compute_font_size_with_context(
                value,
                parent_font_size,
                root_font_size,
                context.viewport_width,
                context.viewport_height,
            )
        })
        .unwrap_or_else(|| {
            log::trace!("font-size not computable; using parent size");
            parent_font_size
        });
    properties.insert("font-size".to_owned(), values::format_px(font_size));
    if let Some(value) = properties.get("letter-spacing").cloned() {
        let spacing = if value.eq_ignore_ascii_case("normal") {
            Some(0.0)
        } else {
            values::parse_length(&value).map(|length| {
                length.to_px(&values::LengthContext {
                    font_size,
                    root_font_size,
                    viewport_width: context.viewport_width,
                    viewport_height: context.viewport_height,
                })
            })
        };
        if let Some(spacing) = spacing.filter(|spacing| spacing.is_finite()) {
            properties.insert("letter-spacing".to_owned(), values::format_px(spacing));
        }
    }
    if let Some(percent) = properties
        .get("line-height")
        .and_then(|value| values::parse_percentage(value))
    {
        properties.insert(
            "line-height".to_owned(),
            values::format_px(font_size * percent / 100.0),
        );
    }
    (
        properties
            .into_iter()
            .map(|(property, value)| Declaration { property, value })
            .collect(),
        font_size,
    )
}

fn resolve_computed_values(properties: &mut BTreeMap<String, String>) {
    let variables: BTreeMap<String, String> = properties
        .iter()
        .filter(|(property, _)| property.starts_with("--"))
        .map(|(property, value)| (property.clone(), value.clone()))
        .collect();
    let property_names: Vec<String> = properties.keys().cloned().collect();

    for property in property_names {
        let Some(value) = properties.get(&property).cloned() else {
            continue;
        };
        let Some(mut value) = substitute_variables(&value, &variables, &mut Vec::new()) else {
            properties.remove(&property);
            continue;
        };
        if !property.starts_with("--")
            && let Some(resolved) = values::resolve_length_function(&value)
        {
            value = resolved;
        }
        properties.insert(property, value);
    }
}

fn substitute_variables(
    value: &str,
    variables: &BTreeMap<String, String>,
    stack: &mut Vec<String>,
) -> Option<String> {
    let mut result = String::new();
    let mut index = 0;

    while index < value.len() {
        if !value[index..].to_ascii_lowercase().starts_with("var(") {
            let character = value[index..].chars().next()?;
            result.push(character);
            index += character.len_utf8();
            continue;
        }

        let end = matching_function_end(value, index)?;
        let arguments = split_function_arguments(&value[index + 4..end - 1]);
        let name = arguments.first()?.trim();
        if !name.starts_with("--") {
            return None;
        }

        let replacement = variables
            .get(name)
            .cloned()
            .or_else(|| arguments.get(1).map(|fallback| fallback.to_string()))?;
        if stack.iter().any(|item| item == name) {
            return None;
        }

        stack.push(name.to_owned());
        let resolved = substitute_variables(&replacement, variables, stack)?;
        stack.pop();
        result.push_str(&resolved);
        index = end;
    }

    Some(result)
}

fn matching_function_end(value: &str, start: usize) -> Option<usize> {
    let open = value[start..].find('(')? + start;
    let mut depth: usize = 0;

    for (offset, character) in value[open..].char_indices() {
        match character {
            '(' => depth += 1,
            ')' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(open + offset + 1);
                }
            }
            _ => {}
        }
    }

    None
}

fn split_function_arguments(input: &str) -> Vec<&str> {
    let mut arguments = Vec::new();
    let mut depth: usize = 0;
    let mut start = 0;

    for (index, character) in input.char_indices() {
        match character {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                arguments.push(input[start..index].trim());
                start = index + character.len_utf8();
            }
            _ => {}
        }
    }

    arguments.push(input[start..].trim());
    arguments
}

/// Records `declaration` for its property if it beats the current winner.
///
/// Ties keep the later declaration, although the priority's source-order
/// fields make ties between different declarations impossible.
fn apply<'d>(
    cascaded: &mut HashMap<&'d str, (CascadePriority, &'d str)>,
    declaration: &'d CompiledDeclaration,
    priority: CascadePriority,
) {
    log::trace!(
        "declaration `{}: {}` level={}",
        declaration.property,
        declaration.value,
        priority.level
    );
    match cascaded.entry(declaration.property.as_str()) {
        Entry::Occupied(mut current) => {
            if priority >= current.get().0 {
                current.insert((priority, declaration.value.as_str()));
            }
        }
        Entry::Vacant(slot) => {
            slot.insert((priority, declaration.value.as_str()));
        }
    }
}

/// The initial `color`, taken from the user-agent `html` rule.
fn initial_color_value() -> String {
    user_agent_stylesheet()
        .rules
        .iter()
        .find(|rule| rule.selector.0 == "html")
        .and_then(|rule| {
            rule.declarations
                .iter()
                .find(|item| item.property == "color")
        })
        .expect("user-agent stylesheet must define html color")
        .value
        .clone()
}

pub(crate) fn is_inherited_property(property: &str) -> bool {
    matches!(
        property,
        "color"
            | "font-family"
            | "font-size"
            | "font-style"
            | "font-weight"
            | "line-height"
            | "letter-spacing"
            | "text-align"
            | "text-transform"
            | "visibility"
            | "white-space"
            | "word-break"
            | "direction"
            | "writing-mode"
            | "cursor"
            | "text-rendering"
            | "user-select"
    )
}

#[cfg(test)]
mod inline_cache_tests {
    use super::*;
    use std::fmt::Write as _;

    #[test]
    fn identical_text_shares_compiled_declarations_and_entry_count_is_bounded() {
        let cache = Mutex::default();
        let source = "margin: 4px !important";
        let first = InlineStyleCache::get_or_compile(&cache, source);
        assert_eq!(first.len(), 4);
        assert!(first.iter().all(|declaration| declaration.important));
        assert!(Arc::ptr_eq(
            &first,
            &InlineStyleCache::get_or_compile(&cache, source),
        ));
        for width in 0..MAX_INLINE_ENTRIES {
            InlineStyleCache::get_or_compile(&cache, &format!("width: {width}px"));
        }
        let overflow = "height: 32px";
        let first = InlineStyleCache::get_or_compile(&cache, overflow);
        let second = InlineStyleCache::get_or_compile(&cache, overflow);
        assert_eq!(first, second);
        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(
            cache.into_inner().unwrap().entries.len(),
            MAX_INLINE_ENTRIES
        );
    }

    #[test]
    fn expanded_declarations_count_toward_the_payload_budget() {
        let cache = Mutex::default();
        let shorthands = "margin: 1px;".repeat(100);
        for index in 0..MAX_INLINE_ENTRIES {
            let mut source = shorthands.clone();
            write!(source, "height: {index}px").unwrap();
            assert!(source.len() <= MAX_INLINE_SOURCE_BYTES);
            InlineStyleCache::get_or_compile(&cache, &source);
            let guard = cache.lock().unwrap();
            if guard.entries.len() <= index {
                assert!(guard.payload_bytes <= MAX_INLINE_PAYLOAD_BYTES);
                assert!(index > 0);
                return;
            }
        }
        panic!("expanded declarations should exhaust the byte budget before the entry limit");
    }

    #[test]
    fn long_inline_attributes_still_apply_without_being_retained() {
        let mut markup = "<p id='target' style='color: red;".to_owned();
        markup.push_str(&" ".repeat(MAX_INLINE_SOURCE_BYTES));
        markup.push_str("margin: 7px'>Test</p>");
        let document = html::parse_raw_html(markup);
        let target = document.get_element_by_id("target").unwrap();
        let cache = prepare_style_cache(&[]);
        let styles = style_document_with_cache(
            &document,
            &[],
            &cache,
            SelectorState::default(),
            Duration::ZERO,
        );
        assert_eq!(styles.value_for(target, "color"), Some("red"));
        assert_eq!(styles.value_for(target, "margin-top"), Some("7px"));
        assert!(cache.inline_styles.into_inner().unwrap().entries.is_empty());
    }
}

#[cfg(test)]
mod logical_tests {
    use super::logical_to_physical;

    fn map(property: &str, writing_mode: &str, rtl: bool) -> Option<String> {
        logical_to_physical(property, writing_mode, rtl)
    }

    #[test]
    fn horizontal_logical_properties_map_by_direction() {
        let h = "horizontal-tb";
        assert_eq!(
            map("margin-block-start", h, false).as_deref(),
            Some("margin-top")
        );
        assert_eq!(
            map("margin-block-end", h, true).as_deref(),
            Some("margin-bottom")
        );
        assert_eq!(
            map("padding-inline-start", h, false).as_deref(),
            Some("padding-left")
        );
        assert_eq!(
            map("padding-inline-start", h, true).as_deref(),
            Some("padding-right")
        );
        assert_eq!(
            map("padding-inline-end", h, true).as_deref(),
            Some("padding-left")
        );
        assert_eq!(map("inline-size", h, false).as_deref(), Some("width"));
        assert_eq!(map("block-size", h, false).as_deref(), Some("height"));
        assert_eq!(
            map("min-inline-size", h, false).as_deref(),
            Some("min-width")
        );
        assert_eq!(
            map("max-block-size", h, false).as_deref(),
            Some("max-height")
        );
        assert_eq!(
            map("border-inline-start-color", h, true).as_deref(),
            Some("border-right-color")
        );
    }

    #[test]
    fn vertical_writing_modes_swap_axes() {
        assert_eq!(
            map("inline-size", "vertical-rl", false).as_deref(),
            Some("height")
        );
        assert_eq!(
            map("max-block-size", "vertical-lr", false).as_deref(),
            Some("max-width")
        );
        assert_eq!(
            map("margin-block-start", "vertical-rl", false).as_deref(),
            Some("margin-right")
        );
        assert_eq!(
            map("margin-block-start", "vertical-lr", false).as_deref(),
            Some("margin-left")
        );
        assert_eq!(
            map("padding-inline-start", "vertical-rl", false).as_deref(),
            Some("padding-top")
        );
        assert_eq!(
            map("padding-inline-start", "vertical-rl", true).as_deref(),
            Some("padding-bottom")
        );
        assert_eq!(
            map("padding-inline-start", "sideways-lr", false).as_deref(),
            Some("padding-bottom")
        );
    }

    #[test]
    fn non_logical_properties_are_left_alone() {
        for property in [
            "margin-top",
            "margin-block",
            "padding-inline-middle",
            "border-block-start",
            "size",
            "foo-inline-size",
        ] {
            assert_eq!(map(property, "horizontal-tb", false), None, "{property}");
        }
    }
}
