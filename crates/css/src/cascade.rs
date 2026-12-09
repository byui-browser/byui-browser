//! Cascade and inheritance.
//!
//! Selector matching lives in [`crate::matching`]; the rule hash that limits
//! which rules an element is tested against lives in [`crate::rule_index`].

use crate::animation::{Animation, ElementContext, KeyframesRegistry, apply_animations};
use crate::animation_timeline::AnimationRegistry;
use crate::computed::{ComputedStyles, PseudoElement};
use crate::container::{self, ContainerQuery, ContainerSizes};
use crate::matching::{ElementTree, SelectorState, attribute};
use crate::parser::parse_declarations;
use crate::registered::PropertyRegistry;
use crate::rule_index::{CompiledDeclaration, CompiledSheet, RuleIndex, compile_declarations};
use crate::stylesheet::{
    AtRule, Declaration, Dom, Rule, Selector, Specificity, StyleContext, Stylesheet,
};
use crate::user_agent::{user_agent_compiled, user_agent_stylesheet};
use crate::values;
use html::{NodeID, NodeKind};
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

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

/// The internal computed property naming which of `border` and `background`
/// author-origin declarations set on an element, as space-separated words;
/// absent when neither is. Layout reads it to decide whether a form control
/// keeps its native appearance (HTML §15.5.1: a control the author has given
/// a border or background is drawn with plain CSS). Not inherited.
pub const AUTHOR_STYLED_PROPERTY: &str = "-internal-author-styled";

/// The parts (`border`, `background`) that author-origin declarations in
/// `cascaded` set, as the value of [`AUTHOR_STYLED_PROPERTY`].
fn author_styled_parts(cascaded: &HashMap<&str, (CascadePriority, &str)>) -> String {
    let author = |prefix: &str| {
        cascaded.iter().any(|(property, (priority, _))| {
            property.starts_with(prefix)
                && !property.ends_with("-radius")
                && (AUTHOR_NORMAL..=INLINE_IMPORTANT).contains(&priority.level)
        })
    };
    let mut parts = Vec::new();
    if author("border-") {
        parts.push("border");
    }
    if author("background") {
        parts.push("background");
    }
    parts.join(" ")
}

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

/// Prepared author CSS for repeated styling in one media environment.
///
/// Owns compiled selectors, declarations, and keyframes. Construct a new value
/// when stylesheets or the viewport/media context change. DOM, interaction
/// state, and animation time may change freely between calls to `style`.
#[derive(Debug)]
pub struct PreparedStyles {
    index: RuleIndex,
    keyframes: KeyframesRegistry,
    registry: PropertyRegistry,
    /// The `@container` query sets that tagged rules refer to.
    containers: Vec<Vec<ContainerQuery>>,
    context: StyleContext,
}

impl PreparedStyles {
    /// Compiles a snapshot of `stylesheets` for `context` (CSS-pixel viewport).
    pub fn new(stylesheets: &[Stylesheet], context: StyleContext) -> Self {
        let mut index = RuleIndex::default();
        index.add_sheet(
            user_agent_compiled(),
            0,
            USER_AGENT_NORMAL,
            USER_AGENT_IMPORTANT,
        );
        let mut containers = Vec::new();
        for (position, sheet) in stylesheets.iter().enumerate() {
            let (expanded, tags) = expand_stylesheet(sheet, context, &mut containers);
            let compiled = CompiledSheet::compile_tagged(&expanded, &tags);
            index.add_sheet(&compiled, position + 1, AUTHOR_NORMAL, AUTHOR_IMPORTANT);
        }
        Self {
            index,
            keyframes: KeyframesRegistry::new(stylesheets),
            registry: PropertyRegistry::new(stylesheets),
            containers,
            context,
        }
    }

    /// Computes fresh styles using cached CSS and current DOM/state/time.
    ///
    /// `time` is elapsed time since the document animation timeline began.
    pub fn style(&self, dom: &Dom, state: SelectorState, time: Duration) -> ComputedStyles {
        style_prepared(dom, self, state, time, None, &ContainerSizes::default()).0
    }

    /// Whether any author sheet has an `@container` rule, so that
    /// [`Self::style_with_containers`] can differ from [`Self::style`].
    pub fn has_container_queries(&self) -> bool {
        !self.containers.is_empty()
    }

    /// Like [`Self::style`], additionally applying `@container` rules whose
    /// queries hold for the nearest matching container ancestor in `sizes`
    /// (see the [`crate::container`] docs for the resulting
    /// style, layout, restyle loop and its limits). With empty `sizes`, no
    /// container rule applies.
    pub fn style_with_containers(
        &self,
        dom: &Dom,
        state: SelectorState,
        time: Duration,
        sizes: &ContainerSizes,
    ) -> ComputedStyles {
        style_prepared(dom, self, state, time, None, sizes).0
    }

    /// Computes fresh styles like [`Self::style`], sampling each animation
    /// from its own start time in `animations` and holding paused ones.
    ///
    /// Afterwards call [`AnimationRegistry::update`] with the result and the
    /// same `time` to record new animations and collect their events.
    pub fn style_with_animations(
        &self,
        dom: &Dom,
        state: SelectorState,
        time: Duration,
        animations: &AnimationRegistry,
    ) -> ComputedStyles {
        style_prepared(
            dom,
            self,
            state,
            time,
            Some(animations),
            &ContainerSizes::default(),
        )
        .0
    }

    /// Combines [`Self::style_with_animations`] and
    /// [`Self::style_with_containers`]: samples animations from their own
    /// start times in `animations` and applies `@container` rules against
    /// the laid-out container `sizes`. Used for the restyle pass after the
    /// first layout, so container queries do not reset animation timing.
    pub fn style_with_animations_and_containers(
        &self,
        dom: &Dom,
        state: SelectorState,
        time: Duration,
        animations: &AnimationRegistry,
        sizes: &ContainerSizes,
    ) -> ComputedStyles {
        style_prepared(dom, self, state, time, Some(animations), sizes).0
    }
}

/// Applies the bundled user-agent stylesheet, author stylesheets, inline
/// styles, and inheritance to an HTML document.
///
/// Legacy presentational attributes (`<td width valign bgcolor>`, `<table
/// cellpadding>`, `<font color>`, ...) take part as author declarations with
/// zero specificity that precede every author style sheet (HTML §15.1).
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
/// (plus rules with no such key), not against every rule. Elements at the
/// same tree depth are styled at the same time on the browser's worker
/// threads ([`common::parallel`]); the result does not depend on how many
/// there are.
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

/// Styles the document like [`style_document_with_state_at`], evaluating
/// media queries and viewport units against `context` (the real viewport
/// size, color-scheme preference, and pixel ratio) instead of the defaults.
pub fn style_document_with_state_context_at(
    dom: &Dom,
    stylesheets: &[Stylesheet],
    state: SelectorState,
    time: Duration,
    context: StyleContext,
) -> ComputedStyles {
    style_document_with_stats_context(dom, stylesheets, state, time, context).0
}

fn style_document_with_stats_context(
    dom: &Dom,
    stylesheets: &[Stylesheet],
    state: SelectorState,
    time: Duration,
    context: StyleContext,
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

    let prepared = PreparedStyles::new(stylesheets, context);
    style_prepared(
        dom,
        &prepared,
        state,
        time,
        None,
        &ContainerSizes::default(),
    )
}

fn style_prepared(
    dom: &Dom,
    prepared: &PreparedStyles,
    state: SelectorState,
    time: Duration,
    timeline: Option<&AnimationRegistry>,
    sizes: &ContainerSizes,
) -> (ComputedStyles, CascadeStats) {
    let context = prepared.context;
    let index = &prepared.index;
    let keyframes = &prepared.keyframes;
    let registry = &prepared.registry;
    let time = time.as_secs_f64();
    let tree = ElementTree::new(dom, state);
    let initial_color = initial_color_value();
    let run = CascadeRun {
        dom,
        index,
        tree: &tree,
        keyframes,
        registry,
        containers: &prepared.containers,
        sizes,
        time,
        timeline,
        context,
        initial_color: &initial_color,
    };

    // An element's computed style needs its parent's, and nothing else from
    // other elements, so elements at the same depth are styled in parallel,
    // one depth after another. Each entry is an element's node index and the
    // node index of the parent it inherits from.
    let nodes = dom.get_nodes();
    let mut depths: Vec<Option<usize>> = vec![None; nodes.len()];
    let mut levels: Vec<Vec<(usize, Option<usize>)>> = Vec::new();
    for (node_index, node) in nodes.iter().enumerate() {
        if !matches!(node.get_kind(), NodeKind::Element(_)) {
            continue;
        }
        // Inherit only from an element earlier in the arena; anything else
        // is treated as having no parent.
        let parent = node
            .get_parent()
            .map(|parent| parent.get())
            .filter(|&parent| parent < node_index && depths[parent].is_some());
        let depth = match parent.and_then(|parent| depths[parent]) {
            Some(parent_depth) => parent_depth + 1,
            // The first element is the root: its font size is the `rem`
            // unit for every other element, so it is styled alone, first.
            None if levels.is_empty() => 0,
            None => 1,
        };
        depths[node_index] = Some(depth);
        if levels.len() <= depth {
            levels.resize_with(depth + 1, Vec::new);
        }
        levels[depth].push((node_index, parent));
    }

    let mut styled: Vec<Option<StyledElement>> = Vec::new();
    styled.resize_with(nodes.len(), || None);
    let mut root_font_size = None;
    for level in &levels {
        let results = common::parallel::map_init(level, Vec::new, |candidates, &(node, parent)| {
            let parent = parent
                .and_then(|parent| styled[parent].as_ref())
                .map(|parent| parent.declarations.as_slice());
            run.style_element(node, parent, root_font_size, candidates)
        });
        for (&(node, _), result) in level.iter().zip(results) {
            if root_font_size.is_none() {
                root_font_size = Some(result.font_size);
            }
            styled[node] = Some(result);
        }
    }

    let mut stats = CascadeStats {
        indexed_selectors: index.rules.len(),
        ..CascadeStats::default()
    };
    let mut running_animations = 0;
    let mut animations: Vec<(NodeID, Vec<Animation>)> = Vec::new();
    let mut computed: Vec<(NodeID, Vec<Declaration>)> = Vec::new();
    let mut pseudo: Vec<((NodeID, PseudoElement), Vec<Declaration>)> = Vec::new();
    for (node_index, element) in styled.into_iter().enumerate() {
        let Some(element) = element else {
            continue;
        };
        stats.elements += 1;
        stats.selectors_checked += element.selectors_checked;
        stats.selectors_matched += element.selectors_matched;
        stats.declarations_applied += element.declarations_applied;
        running_animations += element.running_animations;
        if !element.animations.is_empty() {
            animations.push((NodeID::new(node_index), element.animations));
        }
        for (which, declarations) in element.pseudo {
            pseudo.push(((NodeID::new(node_index), which), declarations));
        }
        computed.push((NodeID::new(node_index), element.declarations));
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
    let mut styles = ComputedStyles::new(computed, pseudo, running_animations);
    styles.animations = animations;
    (styles, stats)
}

/// What every element of one cascade run is styled against.
struct CascadeRun<'a> {
    dom: &'a Dom,
    index: &'a RuleIndex,
    tree: &'a ElementTree<'a>,
    keyframes: &'a KeyframesRegistry,
    registry: &'a PropertyRegistry,
    containers: &'a [Vec<ContainerQuery>],
    sizes: &'a ContainerSizes,
    /// Seconds since the origin of the document timeline.
    time: f64,
    /// Per-element animation state, when the caller keeps any.
    timeline: Option<&'a AnimationRegistry>,
    context: StyleContext,
    initial_color: &'a str,
}

/// One element's result from [`CascadeRun::style_element`].
struct StyledElement {
    /// Computed declarations, sorted by property.
    declarations: Vec<Declaration>,
    /// Computed font size in CSS pixels.
    font_size: f32,
    /// Computed declarations of the `::before` and `::after` pseudo-elements
    /// that rules matched, in that order.
    pseudo: Vec<(PseudoElement, Vec<Declaration>)>,
    /// Animations on this element that were delayed or playing.
    running_animations: usize,
    /// Keyframe animations running on this element.
    animations: Vec<Animation>,
    selectors_checked: usize,
    selectors_matched: usize,
    declarations_applied: usize,
}

impl CascadeRun<'_> {
    /// Cascades and computes the style of the element at `node_index`.
    ///
    /// `parent` is the computed style it inherits from. `root_font_size` is
    /// `None` only for the root element, whose own font size it is.
    /// `candidates` is scratch space. Reads nothing that styling another
    /// element writes, so elements with styled parents can run concurrently.
    fn style_element(
        &self,
        node_index: usize,
        parent: Option<&[Declaration]>,
        root_font_size: Option<f32>,
        candidates: &mut Vec<u32>,
    ) -> StyledElement {
        let NodeKind::Element(element) = self.dom.get_nodes()[node_index].get_kind() else {
            unreachable!("only elements are styled");
        };
        let mut stats = CascadeStats::default();
        let mut running_animations = 0;
        let mut animations = Vec::new();

        // Inline declarations must outlive `cascaded`, which borrows them.
        let inline: Vec<CompiledDeclaration> = match attribute(element, "style") {
            Some(style) => {
                let mut inline_errors = Stylesheet::default();
                compile_declarations(&parse_declarations(style, &mut inline_errors, 0))
            }
            None => Vec::new(),
        };

        // Presentational hints (HTML §15.1) are author-level declarations
        // with zero specificity that precede every author style sheet.
        let hint_text =
            crate::presentational::presentational_hints(self.dom, NodeID::new(node_index));
        let hints: Vec<CompiledDeclaration> = if hint_text.is_empty() {
            Vec::new()
        } else {
            let mut hint_errors = Stylesheet::default();
            compile_declarations(&parse_declarations(&hint_text, &mut hint_errors, 0))
        };

        let mut cascaded = HashMap::<&str, (CascadePriority, &str)>::new();
        for (position, declaration) in hints.iter().enumerate() {
            stats.declarations_applied += 1;
            apply(
                &mut cascaded,
                declaration,
                CascadePriority {
                    level: AUTHOR_NORMAL,
                    specificity: Specificity(0, 0, 0),
                    sheet: 0,
                    rule: 0,
                    declaration: position,
                },
            );
        }
        let mut before = HashMap::<&str, (CascadePriority, &str)>::new();
        let mut after = HashMap::<&str, (CascadePriority, &str)>::new();
        self.index.candidates(element, candidates);
        for &candidate in candidates.iter() {
            let indexed = &self.index.rules[candidate as usize];
            stats.selectors_checked += 1;
            if !self.tree.matches(&indexed.rule.selector, node_index) {
                continue;
            }
            if let Some(scope) = indexed.rule.container
                && !container::queries_hold(
                    &self.containers[scope],
                    self.dom,
                    node_index,
                    self.sizes,
                )
            {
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

        // Whether author-origin declarations (style sheets, presentational
        // hints, inline styles) set the border or background, which turns
        // off a form control's native appearance.
        let author_styled = author_styled_parts(&cascaded);

        // Animations do not override `!important` declarations.
        let important: Vec<&str> = cascaded
            .iter()
            .filter(|(_, (priority, _))| priority.level >= AUTHOR_IMPORTANT)
            .map(|(property, _)| *property)
            .collect();
        // Registered custom properties (@property): non-inheriting ones are
        // hidden from the parent and unset ones take their initial value.
        let registered_parent = self.registry.inheritable_parent(parent);
        let parent = registered_parent.as_deref();
        let defaults: Vec<(&str, &str)> = self
            .registry
            .defaults(parent.is_some(), |name| cascaded.contains_key(name))
            .collect();
        for (name, initial) in defaults {
            cascaded.insert(
                name,
                (
                    CascadePriority {
                        level: 0,
                        specificity: Specificity(0, 0, 0),
                        sheet: 0,
                        rule: 0,
                        declaration: 0,
                    },
                    initial,
                ),
            );
        }
        let parent_declarations = parent;
        let root_size = root_font_size.unwrap_or(values::MEDIUM_FONT_SIZE);
        let (mut declarations, font_size) = compute(
            parent_declarations,
            cascaded,
            self.initial_color,
            root_size,
            self.context,
            |properties, parent_font_size| {
                let applied = apply_animations(
                    self.keyframes,
                    properties,
                    self.time,
                    &ElementContext {
                        parent: parent_declarations,
                        parent_font_size,
                        // Before the root's own font size is known, `rem` in the
                        // root's animations uses the parent size, as for `em`.
                        root_font_size: root_font_size.unwrap_or(parent_font_size),
                        important: &important,
                        timeline: self.timeline.map(|timeline| (timeline, node_index)),
                    },
                );
                running_animations += applied.running;
                animations = applied.observed;
            },
        );
        self.registry.validate(&mut declarations);
        if !author_styled.is_empty() {
            declarations.push(Declaration {
                property: AUTHOR_STYLED_PROPERTY.to_owned(),
                value: author_styled,
            });
        }
        // A pseudo-element inherits from its originating element. The root
        // element's own font size is the root size for its pseudo-elements.
        let root_size = root_font_size.unwrap_or(font_size);
        let mut pseudo = Vec::new();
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
                self.initial_color,
                root_size,
                self.context,
                |_, _| {},
            );
            pseudo.push((which, pseudo_declarations));
        }
        StyledElement {
            declarations,
            font_size,
            pseudo,
            running_animations,
            animations,
            selectors_checked: stats.selectors_checked,
            selectors_matched: stats.selectors_matched,
            declarations_applied: stats.declarations_applied,
        }
    }
}

/// Rules of one style sheet after nesting and conditional groups are
/// flattened, with the container-query scope of each rule.
struct Expanded<'a> {
    rules: Vec<Rule>,
    /// For each of `rules`, the index in `conditions` of the `@container`
    /// queries that must hold for it, if it sits inside any.
    tags: Vec<Option<usize>>,
    /// Container query sets shared by every sheet of a [`PreparedStyles`].
    conditions: &'a mut Vec<Vec<ContainerQuery>>,
}

impl Expanded<'_> {
    /// The scope inside `scope` of an `@container` rule with `prelude`.
    fn enter_container(&mut self, scope: Option<usize>, prelude: &str) -> Option<usize> {
        let mut queries = scope.map_or_else(Vec::new, |scope| self.conditions[scope].clone());
        queries.push(ContainerQuery::parse(prelude));
        self.conditions.push(queries);
        Some(self.conditions.len() - 1)
    }
}

fn expand_stylesheet(
    sheet: &Stylesheet,
    context: StyleContext,
    conditions: &mut Vec<Vec<ContainerQuery>>,
) -> (Stylesheet, Vec<Option<usize>>) {
    let mut out = Expanded {
        rules: Vec::new(),
        tags: Vec::new(),
        conditions,
    };
    for rule in &sheet.rules {
        expand_rule(rule, None, &mut out, None, context);
    }
    for at_rule in &sheet.at_rules {
        expand_nested_at_rule(at_rule, None, &mut out, None, context);
    }
    let expanded = Stylesheet {
        source: sheet.source.clone(),
        rules: out.rules,
        at_rules: Vec::new(),
        errors: sheet.errors.clone(),
    };
    (expanded, out.tags)
}

/// Expands `at_rule` into `out` if it applies: `@media` and similar group
/// rules directly, `@container` with a new container-query scope.
fn expand_nested_at_rule(
    at_rule: &AtRule,
    parent: Option<&str>,
    out: &mut Expanded,
    scope: Option<usize>,
    context: StyleContext,
) {
    if at_rule.name == "container" {
        let scope = out.enter_container(scope, &at_rule.prelude);
        expand_at_rule(at_rule, parent, out, scope, context);
    } else if at_rule_applies(at_rule, context) {
        expand_at_rule(at_rule, parent, out, scope, context);
    }
}

fn expand_at_rule(
    at_rule: &AtRule,
    parent: Option<&str>,
    out: &mut Expanded,
    scope: Option<usize>,
    context: StyleContext,
) {
    for rule in &at_rule.rules {
        expand_rule(rule, parent, out, scope, context);
    }
    for nested in &at_rule.at_rules {
        expand_nested_at_rule(nested, parent, out, scope, context);
    }
}

fn expand_rule(
    rule: &Rule,
    parent: Option<&str>,
    out: &mut Expanded,
    scope: Option<usize>,
    context: StyleContext,
) {
    let selector = match parent {
        Some(parent) if rule.selector.0.contains('&') => rule.selector.0.replace('&', parent),
        Some(parent) => format!("{parent} {}", rule.selector.0.trim()),
        None => rule.selector.0.trim().to_owned(),
    };
    out.rules.push(Rule {
        selector: Selector(selector.clone()),
        declarations: rule.declarations.clone(),
        nested_rules: Vec::new(),
        nested_at_rules: Vec::new(),
    });
    out.tags.push(scope);
    for child in &rule.nested_rules {
        expand_rule(child, Some(&selector), out, scope, context);
    }
    for at_rule in &rule.nested_at_rules {
        expand_nested_at_rule(at_rule, Some(&selector), out, scope, context);
    }
}

fn at_rule_applies(at_rule: &AtRule, context: StyleContext) -> bool {
    match at_rule.name.as_str() {
        "media" => media_applies(&at_rule.prelude, context),
        "supports" | "layer" | "starting-style" => true,
        // These require layout, container, URL, or document state not owned
        // by the CSS crate's current public API.
        "container" | "scope" | "document" | "-moz-document" => false,
        // @keyframes and descriptor rules do not contribute selectors.
        "keyframes" | "-webkit-keyframes" | "-moz-keyframes" | "font-face" | "page"
        | "property" | "counter-style" => false,
        _ => false,
    }
}

/// Whether the media query list `query` (such as `print` or
/// `screen and (min-width: 600px)`) holds for `context`.
///
/// This is the evaluation `@media` rules get in the cascade, so callers such
/// as `window.matchMedia()` agree with how style sheets apply. An empty list
/// never matches; see [`StyleContext`] for the media features available.
pub fn media_query_matches(query: &str, context: StyleContext) -> bool {
    media_applies(query, context)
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

/// Whether one parenthesized media feature holds for `context` (Media
/// Queries 5).
///
/// Supported: `width`, `height`, `aspect-ratio`, their `min-`/`max-` forms
/// and the `device-` variants (the viewport stands in for the screen);
/// `orientation`; `resolution` (`dppx`, `x`, `dpi`, `dpcm`) and the
/// `-webkit-device-pixel-ratio` aliases; `prefers-color-scheme`; and the
/// features of a desktop screen with a mouse: `hover`/`any-hover: hover`,
/// `pointer`/`any-pointer: fine`, `color`, `scan`-less `grid: 0`,
/// `prefers-reduced-motion`, `prefers-reduced-transparency`,
/// `prefers-contrast: no-preference`, `forced-colors: none`, and
/// `inverted-colors: none`. Boolean forms such as `(hover)` test that the
/// value is not `none` or `0`. Unknown features never match.
fn media_feature_applies(token: &str, context: StyleContext) -> bool {
    let feature = token.trim_matches(|c| c == '(' || c == ')').trim();
    let (name, value) = match feature.split_once(':') {
        Some((name, value)) => (name.trim(), Some(value.trim())),
        None => (feature, None),
    };
    let name = name.to_ascii_lowercase();
    let name = name.as_str();
    let length = |value: &str| {
        values::parse_length(value).map(|length| {
            length.to_px(&values::LengthContext {
                font_size: values::MEDIUM_FONT_SIZE,
                root_font_size: values::MEDIUM_FONT_SIZE,
                viewport_width: context.viewport_width,
                viewport_height: context.viewport_height,
            })
        })
    };
    // Range features: (prefix, actual value, parser for the wanted value).
    let (bare, prefix) = if let Some(rest) = name.strip_prefix("min-") {
        (rest, Some(true))
    } else if let Some(rest) = name.strip_prefix("max-") {
        (rest, Some(false))
    } else {
        (name, None)
    };
    let bare = bare.strip_prefix("device-").unwrap_or(bare);
    let range: Option<(f32, Option<f32>)> = match bare {
        "width" => Some((context.viewport_width, value.and_then(length))),
        "height" => Some((context.viewport_height, value.and_then(length))),
        "aspect-ratio" => Some((
            context.viewport_width / context.viewport_height.max(1.0),
            value.and_then(|value| {
                let (w, h) = value.split_once('/').unwrap_or((value, "1"));
                let (w, h) = (w.trim().parse::<f32>().ok()?, h.trim().parse::<f32>().ok()?);
                (h > 0.0).then_some(w / h)
            }),
        )),
        "resolution" => Some((
            context.device_pixel_ratio,
            value.and_then(|value| {
                let value = value.to_ascii_lowercase();
                let number = |suffix: &str| {
                    value
                        .strip_suffix(suffix)
                        .and_then(|number| number.trim().parse::<f32>().ok())
                };
                number("dppx")
                    .or_else(|| number("x"))
                    .or_else(|| number("dpi").map(|dpi| dpi / 96.0))
                    .or_else(|| number("dpcm").map(|dpcm| dpcm * 2.54 / 96.0))
            }),
        )),
        "-webkit-pixel-ratio" | "pixel-ratio" | "-webkit-device-pixel-ratio" => Some((
            context.device_pixel_ratio,
            value.and_then(|value| value.parse::<f32>().ok()),
        )),
        _ => None,
    };
    // `-webkit-min-device-pixel-ratio` has its prefix in the middle.
    let range = range.or_else(|| match name {
        "-webkit-min-device-pixel-ratio" | "-webkit-max-device-pixel-ratio" => Some((
            context.device_pixel_ratio,
            value.and_then(|value| value.parse::<f32>().ok()),
        )),
        _ => None,
    });
    let prefix = prefix.or(match name {
        "-webkit-min-device-pixel-ratio" => Some(true),
        "-webkit-max-device-pixel-ratio" => Some(false),
        _ => None,
    });
    if let Some((actual, wanted)) = range {
        return match (wanted, prefix, value) {
            (Some(wanted), Some(true), _) => actual >= wanted - 0.001,
            (Some(wanted), Some(false), _) => actual <= wanted + 0.001,
            (Some(wanted), None, _) => (actual - wanted).abs() < 0.001,
            // `(width)` alone: true when the value is not zero.
            (None, None, None) => actual != 0.0,
            _ => false,
        };
    }
    let value = value.map(str::to_ascii_lowercase);
    let discrete = |actual: &str| match value.as_deref() {
        Some(wanted) => wanted == actual,
        None => actual != "none" && actual != "no-preference" && actual != "0",
    };
    match name {
        "orientation" => discrete(if context.viewport_height >= context.viewport_width {
            "portrait"
        } else {
            "landscape"
        }),
        "prefers-color-scheme" => discrete(if context.prefers_dark {
            "dark"
        } else {
            "light"
        }),
        "hover" | "any-hover" => discrete("hover"),
        "pointer" | "any-pointer" => discrete("fine"),
        "prefers-reduced-motion" | "prefers-reduced-transparency" | "prefers-contrast" => {
            discrete("no-preference")
        }
        "forced-colors" | "inverted-colors" => discrete("none"),
        "grid" => discrete("0"),
        "color" => match value.as_deref() {
            Some(bits) => bits.parse::<u32>().is_ok_and(|bits| bits == 8),
            None => true,
        },
        "min-color" => value
            .as_deref()
            .and_then(|bits| bits.parse::<u32>().ok())
            .is_some_and(|bits| bits <= 8),
        "monochrome" => discrete("0"),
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
    "top",
    "right",
    "bottom",
    "left",
    "user-select",
];

/// The physical property a logical property (CSS Logical Properties 1)
/// stands for under `writing_mode` and `direction: rtl`, or `None` when
/// `property` is not a supported logical property.
///
/// Supported: `{margin,padding}-{block,inline}-{start,end}`,
/// `inset-{block,inline}-{start,end}` (which map to `top`, `right`,
/// `bottom`, or `left`),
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
    let (head, rest) = ["margin-", "padding-", "border-", "inset-"]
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
        ("border-", Some("color" | "style" | "width"))
        | ("margin-" | "padding-" | "inset-", None) => {}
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
        None if head == "inset-" => side.to_owned(),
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
            // A missing `font-size` falls back to the parent's below, so
            // `initial` needs its initial value spelled out.
            None if property == "font-size" => {
                properties.insert(property.to_owned(), "medium".to_owned());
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
        // A longhand of a shorthand that used `var()` is expanded now that
        // the variables are known (CSS Variables 1 §3.2).
        let resolved = match crate::shorthands::pending_shorthand(&value) {
            Some((shorthand, raw)) => substitute_variables(raw, &variables, &mut Vec::new())
                .and_then(|raw| crate::shorthands::resolve_pending(shorthand, &raw, &property)),
            None => substitute_variables(&value, &variables, &mut Vec::new()),
        };
        let Some(mut value) = resolved else {
            properties.remove(&property);
            continue;
        };
        if !property.starts_with("--")
            && let Some(resolved) = values::resolve_length_function(&value)
        {
            value = resolved;
        }
        if !property.starts_with("--") && value.to_ascii_lowercase().contains("color-mix(") {
            // `currentcolor` inside color-mix() is this element's own color;
            // the `color` property itself has no earlier value to use.
            let current = (property != "color")
                .then(|| properties.get("color"))
                .flatten()
                .map(|color| crate::resolve_color_functions(color, None));
            value = crate::resolve_color_functions(&value, current.as_deref());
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
            | "overflow-wrap"
            | "word-wrap"
            | "direction"
            | "writing-mode"
            | "cursor"
            | "text-rendering"
            | "text-decoration-skip-ink"
            | "user-select"
            | "list-style-type"
            | "border-spacing"
            | "border-collapse"
            | "caption-side"
            | "empty-cells"
            // SVG presentation properties that inherit (SVG 2 §13, §11).
            | "fill"
            | "fill-opacity"
            | "fill-rule"
            | "stroke"
            | "stroke-width"
            | "stroke-opacity"
            | "stroke-linecap"
            | "stroke-linejoin"
            | "stroke-miterlimit"
            | "stroke-dasharray"
            | "stroke-dashoffset"
            | "paint-order"
            | "clip-rule"
            | "text-anchor"
    )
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
        assert_eq!(
            map("border-inline-end-width", h, false).as_deref(),
            Some("border-right-width")
        );
        assert_eq!(
            map("border-inline-end-width", h, true).as_deref(),
            Some("border-left-width")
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
