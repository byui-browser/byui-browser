//! The style sheets that apply to a document, and their CSSOM bindings.
//!
//! A [`Document`] decides which author style sheets feed the cascade from
//! its current state, not from a snapshot taken at load time:
//!
//! - every connected `<style>` element, with its current text and `media`;
//! - every connected `<link rel="stylesheet" href>` (without `alternate` or a
//!   `disabled` attribute) whose sheet the browser fetched and attached with
//!   [`Document::set_owned_style_sheet`], with the link's current `media`;
//! - then the constructed sheets in `document.adoptedStyleSheets`.
//!
//! Sheets apply in tree order. A sheet whose CSSOM `disabled` flag is set is
//! skipped, and `media` lists that do not hold are applied as an `@media`
//! block so the cascade evaluates them against the current viewport.
//! [`Document::style_sheet_sources`] returns that list, which both
//! `getComputedStyle()` and the browser's renderer use.
//!
//! Scripts see the sheets through `document.styleSheets`, the `sheet`
//! property of `<link>` and `<style>`, `CSSStyleSheet` (`cssRules`,
//! `insertRule()`, `deleteRule()`, `disabled`, `media`, `href`,
//! `ownerNode`, `replaceSync()`, `replace()`), `CSSRule` objects
//! (`cssText`, `selectorText`, `style`, nested `cssRules` of grouping
//! rules), `new CSSStyleSheet()`, and `document.adoptedStyleSheets`.
//!
//! # Limitations
//!
//! - Rule objects address their rule by position. After `insertRule()` or
//!   `deleteRule()` an older rule object may name a different rule.
//! - Rule text is kept as written: CSSOM does not serialize rules
//!   canonically, and `insertRule()` only checks that its argument is one
//!   rule.
//! - A `<style>` element changed by a script does not follow its `@import`
//!   rules; imports are only expanded by the browser's page loader.
//! - CSSOM edits of a `<style>` sheet are dropped when its text changes, as
//!   a new sheet replaces the old one.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use css::{ComputedStyles, StyleContext};
use html::{HTMLDocument, Namespace, NodeID, NodeKind};
use js::{JsResult, Object, Realm, Value};
use net::Url;

use crate::document::Document;
use crate::element::style::{DeclarationBlock, declaration_object};
use crate::element::thrown_exception;

/// A style sheet the browser fetched for a `<link rel="stylesheet">`
/// element, or the import-expanded text of a `<style>` element.
///
/// Callers attach it to its owner element with
/// [`Document::set_owned_style_sheet`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedStyleSheet {
    /// The URL the sheet was finally served from, after redirects. For a
    /// `<style>` element, the document URL.
    pub url: String,
    /// The sheet's CSS text in cascade order: sheets it `@import`s first,
    /// then the sheet itself. Relative `url()`s are already absolute,
    /// resolved against the URL of the sheet each part came from.
    pub sources: Vec<String>,
}

/// Identifies one style sheet of a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum SheetKey {
    /// The sheet of a `<link>` or `<style>` element.
    Owner(NodeID),
    /// A sheet made with `new CSSStyleSheet()`.
    Constructed(u64),
}

/// An attached [`OwnedStyleSheet`] and, for `<style>`, the element text it
/// was derived from.
#[derive(Debug, Clone)]
struct OwnedEntry {
    /// `Some(text)` for `<style>` elements: the sheet applies while the
    /// element still holds this text.
    basis: Option<String>,
    sheet: Arc<OwnedStyleSheet>,
}

/// CSSOM rule edits of an owned sheet.
#[derive(Debug, Clone)]
struct RuleEdits {
    /// The sheet text the edits started from. When the owner's sheet text
    /// changes, the edits no longer apply.
    basis: String,
    rules: Vec<String>,
}

/// A sheet made with `new CSSStyleSheet()`.
#[derive(Debug, Clone, Default)]
struct ConstructedSheet {
    rules: Vec<String>,
    media: String,
}

/// The last computed style of a document and what it was computed from.
struct StyleCache {
    document: HTMLDocument,
    sources: Vec<String>,
    context: StyleContext,
    sheets: Vec<css::Stylesheet>,
    styles: Arc<ComputedStyles>,
}

/// Per-document style sheet state; see the module documentation.
#[derive(Clone, Default)]
pub(crate) struct StyleSheetState {
    /// When set, the cascade uses exactly these sources and ignores the
    /// document's elements; see [`Document::use_fixed_style_sheets`].
    fixed: Option<Arc<Vec<String>>>,
    owned: HashMap<NodeID, OwnedEntry>,
    edits: HashMap<SheetKey, Arc<RuleEdits>>,
    disabled: HashSet<SheetKey>,
    constructed: HashMap<u64, ConstructedSheet>,
    next_constructed: u64,
    adopted: Vec<u64>,
    context: Option<StyleContext>,
    base_url: Option<Url>,
    /// Script objects handed out for each sheet, so `link.sheet ===
    /// link.sheet`.
    objects: HashMap<SheetKey, Object>,
    cache: Arc<Mutex<Option<StyleCache>>>,
}

impl fmt::Debug for StyleSheetState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StyleSheetState")
            .field("fixed", &self.fixed.as_ref().map(|fixed| fixed.len()))
            .field("owned", &self.owned.len())
            .field("edits", &self.edits.len())
            .field("constructed", &self.constructed.len())
            .field("adopted", &self.adopted)
            .finish_non_exhaustive()
    }
}

/// Which element owns a document sheet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OwnerKind {
    Link,
    Style,
}

/// One sheet of the document, before CSSOM edits.
#[derive(Debug, Clone)]
struct SheetEntry {
    node: NodeID,
    kind: OwnerKind,
    /// The owner's `media` attribute, or "".
    media: String,
    /// The sheet text in cascade order; imports first.
    parts: Vec<String>,
}

/// The media query list of a `media` attribute that restricts a style
/// sheet, or `None` when the sheet always applies.
///
/// An absent, blank, or `all` value applies everywhere. A value that could
/// not be wrapped in an `@media` block (it holds `{`, `}` or `;`) is invalid
/// and becomes `not all`, which matches nothing (Media Queries 4 §3.1).
pub fn stylesheet_media_condition(media: Option<&str>) -> Option<String> {
    let media = media?.trim();
    if media.is_empty() || media.eq_ignore_ascii_case("all") {
        None
    } else if media.contains(['{', '}', ';']) {
        Some("not all".to_owned())
    } else {
        Some(media.to_owned())
    }
}

/// Wraps `source` in an `@media` block for the `media` attribute value, or
/// returns it unchanged when the sheet always applies.
fn wrap_media(source: &str, media: &str) -> String {
    match stylesheet_media_condition(Some(media)) {
        Some(condition) => format!("@media {condition} {{\n{source}\n}}"),
        None => source.to_owned(),
    }
}

/// Rewrites the relative `url()`s of `source` to absolute URLs against
/// `base`, leaving `data:` URLs and fragment references alone. Computed
/// values do not remember which sheet they came from, so sheets are made
/// absolute before they reach the cascade.
pub fn absolutize_css_urls(source: &str, base: &Url) -> String {
    if !source.to_ascii_lowercase().contains("url(") {
        return source.to_owned();
    }
    css::rewrite_urls(source, |url| {
        if url.starts_with('#')
            || url
                .get(..5)
                .is_some_and(|scheme| scheme.eq_ignore_ascii_case("data:"))
        {
            return None;
        }
        base.join(url).ok().map(String::from)
    })
}

fn attribute<'a>(element: &'a html::ElementData, name: &str) -> Option<&'a str> {
    element
        .get_attributes()
        .iter()
        .find(|attribute| attribute.get_name().eq_ignore_ascii_case(name))
        .map(|attribute| attribute.get_value().as_str())
}

/// Whether `element` is an HTML `<link>` that names a style sheet the
/// browser should apply: `rel` holds `stylesheet` but not `alternate`, and
/// it has an `href` and no `disabled` attribute.
fn is_stylesheet_link(element: &html::ElementData) -> bool {
    if element.get_name() != "link" || *element.get_namespace() != Namespace::Html {
        return false;
    }
    let rel = attribute(element, "rel").unwrap_or_default();
    let has = |wanted: &str| {
        rel.split_ascii_whitespace()
            .any(|token| token.eq_ignore_ascii_case(wanted))
    };
    has("stylesheet")
        && !has("alternate")
        && attribute(element, "href").is_some_and(|href| !href.trim().is_empty())
        && attribute(element, "disabled").is_none()
        && is_css_type(element)
}

/// Whether the element's `type` attribute is absent, empty, or `text/css`.
fn is_css_type(element: &html::ElementData) -> bool {
    attribute(element, "type").is_none_or(|kind| {
        let kind = kind.trim();
        kind.is_empty() || kind.eq_ignore_ascii_case("text/css")
    })
}

/// The connected elements of `source` in tree order.
fn tree_order(source: &HTMLDocument) -> Vec<NodeID> {
    let mut order = Vec::new();
    let mut stack = vec![*source.get_root()];
    while let Some(node) = stack.pop() {
        let Some(data) = source.get_node(node) else {
            continue;
        };
        if matches!(data.get_kind(), NodeKind::Element(_)) {
            order.push(node);
        }
        stack.extend(data.get_children().iter().rev().copied());
    }
    order
}

impl Document {
    /// Attaches the fetched style sheet of the `<link>` element `owner`, or
    /// the import-expanded text of the `<style>` element `owner`.
    ///
    /// A link's sheet applies while the link is connected, still names a
    /// style sheet (see the module documentation), and has no `disabled`
    /// attribute; its current `media` attribute decides where. A `<style>`
    /// element's attached sheet applies only while the element's text is
    /// unchanged; after that its current text is used. Attaching replaces
    /// the owner's earlier sheet and drops its CSSOM edits.
    pub fn set_owned_style_sheet(&mut self, owner: NodeID, sheet: OwnedStyleSheet) {
        let basis = self.source_document.as_ref().and_then(|source| {
            match source.get_node(owner).map(html::Node::get_kind) {
                Some(NodeKind::Element(element)) if element.get_name() == "style" => {
                    Some(source.text_content(owner).unwrap_or_default())
                }
                _ => None,
            }
        });
        let state = &mut self.style_sheets;
        state.edits.remove(&SheetKey::Owner(owner));
        state.owned.insert(
            owner,
            OwnedEntry {
                basis,
                sheet: Arc::new(sheet),
            },
        );
    }

    /// Detaches the style sheet attached to `owner`, if any.
    pub fn remove_owned_style_sheet(&mut self, owner: NodeID) {
        self.style_sheets.owned.remove(&owner);
        self.style_sheets.edits.remove(&SheetKey::Owner(owner));
    }

    /// The style sheet attached to `owner` with
    /// [`Self::set_owned_style_sheet`], if any.
    pub fn owned_style_sheet(&self, owner: NodeID) -> Option<&OwnedStyleSheet> {
        self.style_sheets
            .owned
            .get(&owner)
            .map(|entry| entry.sheet.as_ref())
    }

    /// Makes the cascade use exactly `sources`, in order, instead of the
    /// document's `<style>` and `<link>` elements.
    ///
    /// Browsers use this for pages whose style sheets are not tied to
    /// elements, such as built-in pages assembled by hand. CSSOM reads
    /// still describe the document's elements, but their changes no longer
    /// restyle the page.
    pub fn use_fixed_style_sheets(&mut self, sources: Vec<String>) {
        self.style_sheets.fixed = Some(Arc::new(sources));
    }

    /// Whether the cascade follows the document's style sheet elements,
    /// which is the default, rather than a list fixed with
    /// [`Self::use_fixed_style_sheets`].
    pub fn uses_document_style_sheets(&self) -> bool {
        self.style_sheets.fixed.is_none()
    }

    /// Sets the viewport and media the document is styled for, which
    /// `getComputedStyle()` uses. Defaults to [`StyleContext::default`].
    pub fn set_style_context(&mut self, context: StyleContext) {
        self.style_sheets.context = Some(context);
    }

    /// The viewport and media the document is styled for.
    pub fn style_context(&self) -> StyleContext {
        self.style_sheets.context.unwrap_or_default()
    }

    /// Sets the URL that relative `url()`s in `<style>` elements resolve
    /// against: the document URL. Without one they are left relative.
    pub fn set_style_sheet_base_url(&mut self, url: Url) {
        self.style_sheets.base_url = Some(url);
    }

    /// Every connected `<link>` element that names a style sheet to apply
    /// (see the module documentation), in tree order, with its `href`
    /// attribute as written. Browsers fetch these and attach the results
    /// with [`Self::set_owned_style_sheet`].
    pub fn stylesheet_links(&self) -> Vec<(NodeID, String)> {
        let Some(source) = &self.source_document else {
            return Vec::new();
        };
        tree_order(source)
            .into_iter()
            .filter_map(|node| match source.get_node(node)?.get_kind() {
                NodeKind::Element(element) if is_stylesheet_link(element) => {
                    Some((node, attribute(element, "href")?.trim().to_owned()))
                }
                _ => None,
            })
            .collect()
    }

    /// The author style sheet sources the cascade applies now, in cascade
    /// order. Sheets restricted by `media` come wrapped in an `@media`
    /// block. See the module documentation for which sheets apply.
    pub fn style_sheet_sources(&self) -> Vec<String> {
        let state = &self.style_sheets;
        if let Some(fixed) = &state.fixed {
            return fixed.to_vec();
        }
        let mut sources = Vec::new();
        for entry in self.sheet_entries() {
            let key = SheetKey::Owner(entry.node);
            if state.disabled.contains(&key) {
                continue;
            }
            for part in self.effective_parts(&entry) {
                sources.push(wrap_media(&part, &entry.media));
            }
        }
        for id in &state.adopted {
            let key = SheetKey::Constructed(*id);
            if state.disabled.contains(&key) {
                continue;
            }
            if let Some(sheet) = state.constructed.get(id) {
                sources.push(wrap_media(&sheet.rules.join("\n"), &sheet.media));
            }
        }
        sources
    }

    /// Computes every element's style from the current DOM, style sheets,
    /// and [`Self::style_context`]. Repeated calls without changes reuse
    /// the last result.
    pub(crate) fn cascade(&self, source: &HTMLDocument) -> Arc<ComputedStyles> {
        let sources = self.style_sheet_sources();
        let context = self.style_context();
        let mut cache = self
            .style_sheets
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(cached) = cache.as_ref()
            && cached.context == context
            && cached.sources == sources
            && cached.document == *source
        {
            return Arc::clone(&cached.styles);
        }
        // Reparse only the sheets whose text changed.
        let previous = cache.take();
        let sheets: Vec<css::Stylesheet> = sources
            .iter()
            .enumerate()
            .map(|(index, text)| {
                previous
                    .as_ref()
                    .and_then(|previous| {
                        (previous.sources.get(index) == Some(text))
                            .then(|| previous.sheets[index].clone())
                    })
                    .unwrap_or_else(|| css::parse_stylesheet(text))
            })
            .collect();
        let styles = Arc::new(css::style_document_with_context(source, &sheets, context));
        *cache = Some(StyleCache {
            document: source.clone(),
            sources,
            context,
            sheets,
            styles: Arc::clone(&styles),
        });
        styles
    }

    /// The document's sheets in tree order, before CSSOM edits.
    fn sheet_entries(&self) -> Vec<SheetEntry> {
        let Some(source) = &self.source_document else {
            return Vec::new();
        };
        tree_order(source)
            .into_iter()
            .filter_map(|node| self.sheet_entry_in(source, node))
            .collect()
    }

    /// The sheet `node` owns now, if it is a connected element with one.
    fn sheet_entry(&self, node: NodeID) -> Option<SheetEntry> {
        let source = self.source_document.as_ref()?;
        if !self.is_connected(node) {
            return None;
        }
        self.sheet_entry_in(source, node)
    }

    fn sheet_entry_in(&self, source: &HTMLDocument, node: NodeID) -> Option<SheetEntry> {
        let NodeKind::Element(element) = source.get_node(node)?.get_kind() else {
            return None;
        };
        let media = attribute(element, "media").unwrap_or_default().to_owned();
        let owned = self.style_sheets.owned.get(&node);
        match element.get_name().as_str() {
            "link" if is_stylesheet_link(element) => Some(SheetEntry {
                node,
                kind: OwnerKind::Link,
                media,
                parts: owned?.sheet.sources.clone(),
            }),
            "style"
                if *element.get_namespace() == Namespace::Html
                    && self.allow_inline_style_elements()
                    && attribute(element, "disabled").is_none()
                    && is_css_type(element) =>
            {
                let text = source.text_content(node).unwrap_or_default();
                let parts = match owned {
                    Some(entry) if entry.basis.as_deref() == Some(text.as_str()) => {
                        entry.sheet.sources.clone()
                    }
                    _ => vec![match &self.style_sheets.base_url {
                        Some(base) => absolutize_css_urls(&text, base),
                        None => text,
                    }],
                };
                Some(SheetEntry {
                    node,
                    kind: OwnerKind::Style,
                    media,
                    parts,
                })
            }
            _ => None,
        }
    }

    /// `entry`'s parts with CSSOM edits applied to the sheet's own text.
    fn effective_parts(&self, entry: &SheetEntry) -> Vec<String> {
        let mut parts = entry.parts.clone();
        if let (Some(edits), Some(last)) = (
            self.style_sheets.edits.get(&SheetKey::Owner(entry.node)),
            parts.last_mut(),
        ) && edits.basis == *last
        {
            *last = edits.rules.join("\n");
        }
        parts
    }

    /// Whether `key` names a sheet that exists now.
    fn sheet_exists(&self, key: SheetKey) -> bool {
        match key {
            SheetKey::Owner(node) => self.sheet_entry(node).is_some(),
            SheetKey::Constructed(id) => self.style_sheets.constructed.contains_key(&id),
        }
    }

    /// The top-level rules of the sheet `key`, as CSS text.
    fn sheet_rules(&self, key: SheetKey) -> Option<Vec<String>> {
        match key {
            SheetKey::Constructed(id) => self
                .style_sheets
                .constructed
                .get(&id)
                .map(|sheet| sheet.rules.clone()),
            SheetKey::Owner(node) => {
                let entry = self.sheet_entry(node)?;
                let last = entry.parts.last().cloned().unwrap_or_default();
                match self.style_sheets.edits.get(&key) {
                    Some(edits) if edits.basis == last => Some(edits.rules.clone()),
                    _ => Some(split_rules(&last)),
                }
            }
        }
    }

    /// Runs `edit` on the top-level rules of the sheet `key` and keeps the
    /// result. Returns `None` when the sheet does not exist.
    fn edit_sheet_rules<R>(
        &mut self,
        key: SheetKey,
        edit: impl FnOnce(&mut Vec<String>) -> R,
    ) -> Option<R> {
        match key {
            SheetKey::Constructed(id) => self
                .style_sheets
                .constructed
                .get_mut(&id)
                .map(|sheet| edit(&mut sheet.rules)),
            SheetKey::Owner(node) => {
                let basis = self
                    .sheet_entry(node)?
                    .parts
                    .last()
                    .cloned()
                    .unwrap_or_default();
                let mut rules = self.sheet_rules(key)?;
                let result = edit(&mut rules);
                self.style_sheets
                    .edits
                    .insert(key, Arc::new(RuleEdits { basis, rules }));
                Some(result)
            }
        }
    }

    /// The `media` text of the sheet `key`.
    fn sheet_media(&self, key: SheetKey) -> String {
        match key {
            SheetKey::Owner(node) => self
                .sheet_entry(node)
                .map(|entry| entry.media)
                .unwrap_or_default(),
            SheetKey::Constructed(id) => self
                .style_sheets
                .constructed
                .get(&id)
                .map(|sheet| sheet.media.clone())
                .unwrap_or_default(),
        }
    }
}

// ---------------------------------------------------------------------------
// CSS text helpers
// ---------------------------------------------------------------------------

/// Splits CSS `source` into its top-level rules: block rules up to their
/// matching `}` and `@` statements up to their `;`. Comments between rules
/// and stray tokens outside a rule are dropped; an unterminated last block
/// is closed.
pub(crate) fn split_rules(source: &str) -> Vec<String> {
    let mut rules = Vec::new();
    let mut depth = 0usize;
    let mut start: Option<usize> = None;
    let mut chars = source.char_indices().peekable();
    while let Some((index, character)) = chars.next() {
        match character {
            '/' if chars.peek().is_some_and(|(_, next)| *next == '*') => {
                chars.next();
                let mut previous = ' ';
                for (_, inner) in chars.by_ref() {
                    if previous == '*' && inner == '/' {
                        break;
                    }
                    previous = inner;
                }
            }
            '"' | '\'' => {
                start.get_or_insert(index);
                while let Some((_, inner)) = chars.next() {
                    if inner == '\\' {
                        chars.next();
                    } else if inner == character || inner == '\n' {
                        break;
                    }
                }
            }
            '\\' => {
                start.get_or_insert(index);
                chars.next();
            }
            '{' => {
                start.get_or_insert(index);
                depth += 1;
            }
            '}' => {
                if depth > 0 {
                    depth -= 1;
                    if depth == 0
                        && let Some(begin) = start.take()
                    {
                        rules.push(source[begin..=index].trim().to_owned());
                    }
                }
            }
            ';' if depth == 0 => {
                if let Some(begin) = start.take() {
                    let statement = source[begin..=index].trim();
                    if statement.starts_with('@') {
                        rules.push(statement.to_owned());
                    }
                }
            }
            character if character.is_whitespace() => {}
            _ => {
                start.get_or_insert(index);
            }
        }
    }
    if let Some(begin) = start
        && depth > 0
    {
        let mut rule = source[begin..].trim().to_owned();
        rule.push_str(&"}".repeat(depth));
        rules.push(rule);
    }
    rules
}

/// Splits a block rule into its prelude (selector or at-rule prelude, with
/// the at-keyword) and the text between its outer braces.
fn split_block(rule: &str) -> Option<(String, String)> {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut open = None;
    for (index, character) in rule.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match (quote, character) {
            (_, '\\') => escaped = true,
            (Some(active), _) if character == active => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(character),
            (None, '{') => {
                open = Some(index);
                break;
            }
            _ => {}
        }
    }
    let open = open?;
    let close = rule.rfind('}').filter(|close| *close > open)?;
    Some((
        rule[..open].trim().to_owned(),
        rule[open + 1..close].trim().to_owned(),
    ))
}

/// Joins a prelude and child rules back into one block rule.
fn join_block(prelude: &str, children: &[String]) -> String {
    if children.is_empty() {
        format!("{prelude} {{ }}")
    } else {
        format!("{prelude} {{\n{}\n}}", children.join("\n"))
    }
}

/// The at-keyword of `rule` (`media` for `@media ...`), or `None` for a
/// style rule.
fn at_keyword(rule: &str) -> Option<String> {
    let rest = rule.strip_prefix('@')?;
    let end = rest
        .find(|character: char| !(character.is_alphanumeric() || character == '-'))
        .unwrap_or(rest.len());
    Some(rest[..end].to_ascii_lowercase())
}

/// Whether rules nested in `rule` are themselves rules (grouping rules
/// such as `@media` and `@supports`).
fn is_grouping(rule: &str) -> bool {
    matches!(
        at_keyword(rule).as_deref(),
        Some("media" | "supports" | "layer" | "container" | "document" | "-moz-document")
    ) && split_block(rule).is_some()
}

/// Runs `edit` on the rule list at `path` inside `rules`: the top level
/// for an empty path, else the children of the grouping rule at
/// `path[0]`, recursively, which are written back into that rule. Returns
/// `None` when the path does not name a grouping rule.
fn edit_rules<R>(
    rules: &mut Vec<String>,
    path: &[usize],
    edit: impl FnOnce(&mut Vec<String>) -> R,
) -> Option<R> {
    let Some((&first, rest)) = path.split_first() else {
        return Some(edit(rules));
    };
    let rule = rules.get_mut(first)?;
    if !is_grouping(rule) {
        return None;
    }
    let (prelude, body) = split_block(rule)?;
    let mut children = split_rules(&body);
    let result = edit_rules(&mut children, rest, edit)?;
    *rule = join_block(&prelude, &children);
    Some(result)
}

/// The rule list at `path` inside `rules`.
fn rules_at(rules: &[String], path: &[usize]) -> Option<Vec<String>> {
    let Some((&first, rest)) = path.split_first() else {
        return Some(rules.to_vec());
    };
    let rule = rules.get(first)?;
    if !is_grouping(rule) {
        return None;
    }
    let (_, body) = split_block(rule)?;
    rules_at(&split_rules(&body), rest)
}

/// The rule at `path` inside `rules`.
fn rule_at(rules: &[String], path: &[usize]) -> Option<String> {
    let (&last, parent) = path.split_last()?;
    rules_at(rules, parent)?.get(last).cloned()
}

// ---------------------------------------------------------------------------
// Script bindings
// ---------------------------------------------------------------------------

type SharedDocument = Arc<Mutex<Document>>;

fn lock(document: &SharedDocument) -> std::sync::MutexGuard<'_, Document> {
    document.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Applies ECMAScript `ToBoolean`.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Undefined | Value::Null => false,
        Value::Boolean(value) => *value,
        Value::Number(value) => *value != 0.0 && !value.is_nan(),
        Value::String(value) => !value.is_empty(),
        Value::Function(_) | Value::Object(_) | Value::Array(_) => true,
    }
}

fn index_argument(value: Option<&Value>, default: usize) -> JsResult<usize> {
    let number = match value {
        None | Some(Value::Undefined) => return Ok(default),
        Some(Value::Number(number)) => *number,
        Some(other) => other.to_string().trim().parse::<f64>().unwrap_or(0.0),
    };
    if !number.is_finite() {
        return Ok(0);
    }
    if number < 0.0 {
        return Err(thrown_exception(
            "IndexSizeError",
            "The index is not in the allowed range.",
        ));
    }
    Ok(number.trunc() as usize)
}

/// Checks that `text` is exactly one rule and returns it trimmed.
fn parse_one_rule(text: &str) -> JsResult<String> {
    let rules = split_rules(text);
    match rules.as_slice() {
        [rule] if rule.contains('{') || rule.starts_with('@') => Ok(rule.clone()),
        _ => Err(thrown_exception(
            "SyntaxError",
            "Failed to parse the rule: expected exactly one CSS rule.",
        )),
    }
}

/// `insertRule(rule, index)` on the rule list at `path` of sheet `key`.
fn insert_rule(
    document: &SharedDocument,
    key: SheetKey,
    path: &[usize],
    arguments: &[Value],
) -> JsResult<Value> {
    let rule = parse_one_rule(&arguments.first().map(Value::to_string).unwrap_or_default())?;
    let mut locked = lock(document);
    let path = path.to_vec();
    let result = locked.edit_sheet_rules(key, |rules| {
        let index_value = arguments.get(1);
        edit_rules(rules, &path, |list| {
            let index = index_argument(index_value, 0)?;
            if index > list.len() {
                return Err(thrown_exception(
                    "IndexSizeError",
                    "The index is greater than the number of rules.",
                ));
            }
            list.insert(index, rule);
            Ok(index)
        })
    });
    match result.flatten() {
        Some(Ok(index)) => Ok(Value::Number(index as f64)),
        Some(Err(error)) => Err(error),
        None => Err(thrown_exception(
            "InvalidStateError",
            "The style sheet is no longer available.",
        )),
    }
}

/// `deleteRule(index)` on the rule list at `path` of sheet `key`.
fn delete_rule(
    document: &SharedDocument,
    key: SheetKey,
    path: &[usize],
    arguments: &[Value],
) -> JsResult<Value> {
    let mut locked = lock(document);
    let path = path.to_vec();
    let result = locked.edit_sheet_rules(key, |rules| {
        edit_rules(rules, &path, |list| {
            let index = index_argument(arguments.first(), 0)?;
            if index >= list.len() {
                return Err(thrown_exception(
                    "IndexSizeError",
                    "The index is not less than the number of rules.",
                ));
            }
            list.remove(index);
            Ok(())
        })
    });
    match result.flatten() {
        Some(Ok(())) => Ok(Value::Undefined),
        Some(Err(error)) => Err(error),
        None => Err(thrown_exception(
            "InvalidStateError",
            "The style sheet is no longer available.",
        )),
    }
}

/// Installs `insertRule()` and `deleteRule()` for the rule list at `path`.
fn install_rule_list_methods(
    object: &Object,
    document: &SharedDocument,
    key: SheetKey,
    path: Vec<usize>,
) {
    let insert_document = Arc::clone(document);
    let insert_path = path.clone();
    object.set_method(
        "insertRule",
        Arc::new(move |arguments| insert_rule(&insert_document, key, &insert_path, arguments)),
    );
    let delete_document = Arc::clone(document);
    object.set_method(
        "deleteRule",
        Arc::new(move |arguments| delete_rule(&delete_document, key, &path, arguments)),
    );
}

/// A snapshot `CSSRuleList` of the rules at `path` in sheet `key`.
fn rule_list(document: &SharedDocument, key: SheetKey, path: &[usize]) -> Value {
    let rules = lock(document)
        .sheet_rules(key)
        .and_then(|rules| rules_at(&rules, path))
        .unwrap_or_default();
    let list = Object::new();
    let mut items = Vec::with_capacity(rules.len());
    for (index, text) in rules.iter().enumerate() {
        let mut rule_path = path.to_vec();
        rule_path.push(index);
        let rule = Value::Object(rule_object(document, key, rule_path, text));
        list.set(index.to_string(), rule.clone());
        items.push(rule);
    }
    list.set("length", Value::Number(rules.len() as f64));
    list.set_method(
        "item",
        Arc::new(move |arguments| {
            let index = match arguments.first() {
                Some(Value::Number(number)) if *number >= 0.0 => *number as usize,
                _ => return Ok(Value::Null),
            };
            Ok(items.get(index).cloned().unwrap_or(Value::Null))
        }),
    );
    Value::Array(list)
}

/// The `CSSRule.type` constant for `rule`.
fn rule_type(rule: &str) -> f64 {
    match at_keyword(rule).as_deref() {
        None => 1.0,
        Some("charset") => 2.0,
        Some("import") => 3.0,
        Some("media") => 4.0,
        Some("font-face") => 5.0,
        Some("page") => 6.0,
        Some("keyframes" | "-webkit-keyframes") => 7.0,
        Some("namespace") => 10.0,
        Some("supports") => 12.0,
        _ => 0.0,
    }
}

/// The declarations of the style rule at `path` in sheet `key`.
struct RuleDeclarations {
    document: SharedDocument,
    key: SheetKey,
    path: Vec<usize>,
}

impl RuleDeclarations {
    fn rule(&self) -> Option<String> {
        let rules = lock(&self.document).sheet_rules(self.key)?;
        rule_at(&rules, &self.path)
    }

    /// Replaces the rule at the path with `make(old rule)`.
    fn replace_rule(&self, make: impl FnOnce(&str) -> Option<String>) {
        let Some((&last, parent)) = self.path.split_last() else {
            return;
        };
        let mut locked = lock(&self.document);
        locked.edit_sheet_rules(self.key, |rules| {
            edit_rules(rules, parent, |list| {
                if let Some(rule) = list.get(last)
                    && let Some(replacement) = make(rule)
                {
                    list[last] = replacement;
                }
            })
        });
    }
}

impl DeclarationBlock for RuleDeclarations {
    fn text(&self) -> String {
        self.rule()
            .and_then(|rule| split_block(&rule))
            .map(|(_, body)| body)
            .unwrap_or_default()
    }

    fn set_text(&self, text: &str) {
        self.replace_rule(|rule| {
            let (prelude, _) = split_block(rule)?;
            Some(if text.trim().is_empty() {
                format!("{prelude} {{ }}")
            } else {
                format!("{prelude} {{ {} }}", text.trim())
            })
        });
    }
}

/// A `CSSRule` object for the rule at `path` in sheet `key`, whose text was
/// `text` when the object was made.
fn rule_object(document: &SharedDocument, key: SheetKey, path: Vec<usize>, text: &str) -> Object {
    let rule = Object::new();
    crate::cssom_interfaces::adopt_rule(&rule, rule_type(text));
    rule.set_read_only("type", Value::Number(rule_type(text)));
    rule.set_read_only("parentRule", Value::Null);
    let declarations = Arc::new(RuleDeclarations {
        document: Arc::clone(document),
        key,
        path: path.clone(),
    });
    let text_declarations = Arc::clone(&declarations);
    let snapshot = text.to_owned();
    rule.define_accessor(
        "cssText",
        Arc::new(move || {
            Ok(Value::String(
                text_declarations.rule().unwrap_or_else(|| snapshot.clone()),
            ))
        }),
        None,
    );
    let sheet_document = Arc::clone(document);
    rule.define_accessor(
        "parentStyleSheet",
        Arc::new(move || Ok(Value::Object(sheet_object(&sheet_document, key)))),
        None,
    );
    match at_keyword(text) {
        None => {
            let selector_declarations = Arc::clone(&declarations);
            let set_declarations = Arc::clone(&declarations);
            rule.define_accessor(
                "selectorText",
                Arc::new(move || {
                    Ok(Value::String(
                        selector_declarations
                            .rule()
                            .and_then(|rule| split_block(&rule))
                            .map(|(prelude, _)| prelude)
                            .unwrap_or_default(),
                    ))
                }),
                Some(Arc::new(move |value| {
                    let selector = value.to_string();
                    if selector.contains(['{', '}']) || selector.trim().is_empty() {
                        return Ok(());
                    }
                    set_declarations.replace_rule(|rule| {
                        let (_, body) = split_block(rule)?;
                        Some(format!("{} {{ {body} }}", selector.trim()))
                    });
                    Ok(())
                })),
            );
            rule.set_read_only("style", Value::Object(declaration_object(declarations)));
        }
        Some(keyword) => {
            let prelude = split_block(text)
                .map(|(prelude, _)| prelude)
                .unwrap_or_else(|| text.trim_end_matches(';').to_owned());
            let condition = prelude
                .get(keyword.len() + 1..)
                .unwrap_or_default()
                .trim()
                .to_owned();
            match keyword.as_str() {
                "media" | "supports" | "container" | "layer" => {
                    rule.set_read_only("conditionText", Value::String(condition.clone()));
                    if keyword == "media" {
                        rule.set_read_only("media", Value::Object(static_media_list(&condition)));
                    }
                    let list_document = Arc::clone(document);
                    let list_path = path.clone();
                    rule.define_accessor(
                        "cssRules",
                        Arc::new(move || Ok(rule_list(&list_document, key, &list_path))),
                        None,
                    );
                    install_rule_list_methods(&rule, document, key, path);
                }
                "import" => {
                    let href = condition
                        .trim_start_matches("url(")
                        .split([')', ' '])
                        .next()
                        .unwrap_or_default()
                        .trim_matches(['"', '\''])
                        .to_owned();
                    rule.set_read_only("href", Value::String(href));
                    rule.set_read_only("styleSheet", Value::Null);
                }
                "keyframes" | "-webkit-keyframes" => {
                    rule.set_read_only("name", Value::String(condition));
                }
                "font-face" | "page" => {
                    rule.set_read_only("style", Value::Object(declaration_object(declarations)));
                }
                _ => {}
            }
        }
    }
    rule
}

/// A read-only `MediaList` for `media`.
fn static_media_list(media: &str) -> Object {
    let list = Object::new();
    let media = media.trim().to_owned();
    let items: Vec<String> = media
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect();
    list.set_read_only("mediaText", Value::String(media));
    list.set_read_only("length", Value::Number(items.len() as f64));
    for (index, item) in items.iter().enumerate() {
        list.set(index.to_string(), Value::String(item.clone()));
    }
    list.set_method(
        "item",
        Arc::new(move |arguments| {
            let index = match arguments.first() {
                Some(Value::Number(number)) if *number >= 0.0 => *number as usize,
                _ => return Ok(Value::Null),
            };
            Ok(items
                .get(index)
                .map_or(Value::Null, |item| Value::String(item.clone())))
        }),
    );
    list
}

/// The live `MediaList` of sheet `key`. For an element's sheet, writing
/// `mediaText` sets the element's `media` attribute.
fn media_list(document: &SharedDocument, key: SheetKey) -> Object {
    let list = Object::new();
    let read_document = Arc::clone(document);
    let read = move || lock(&read_document).sheet_media(key);
    let text_read = read.clone();
    let write_document = Arc::clone(document);
    list.define_accessor(
        "mediaText",
        Arc::new(move || Ok(Value::String(text_read()))),
        Some(Arc::new(move |value| {
            let media = match value {
                Value::Null => String::new(),
                value => value.to_string(),
            };
            let mut locked = lock(&write_document);
            match key {
                SheetKey::Owner(node) => {
                    locked.set_attribute(node, "media", &media)?;
                }
                SheetKey::Constructed(id) => {
                    if let Some(sheet) = locked.style_sheets.constructed.get_mut(&id) {
                        sheet.media = media;
                    }
                }
            }
            Ok(())
        })),
    );
    let length_read = read.clone();
    list.define_accessor(
        "length",
        Arc::new(move || {
            Ok(Value::Number(
                length_read()
                    .split(',')
                    .filter(|item| !item.trim().is_empty())
                    .count() as f64,
            ))
        }),
        None,
    );
    list.set_method(
        "item",
        Arc::new(move |arguments| {
            let index = match arguments.first() {
                Some(Value::Number(number)) if *number >= 0.0 => *number as usize,
                _ => return Ok(Value::Null),
            };
            Ok(read()
                .split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .nth(index)
                .map_or(Value::Null, |item| Value::String(item.to_owned())))
        }),
    );
    list
}

/// The `CSSStyleSheet` object for sheet `key`, made once per sheet.
pub(crate) fn sheet_object(document: &SharedDocument, key: SheetKey) -> Object {
    if let Some(object) = lock(document).style_sheets.objects.get(&key) {
        return object.clone();
    }
    let sheet = Object::new();
    crate::cssom_interfaces::adopt_sheet(&sheet);
    sheet.set_read_only("type", Value::String("text/css".into()));
    sheet.set_read_only("parentStyleSheet", Value::Null);
    sheet.set_read_only("ownerRule", Value::Null);
    let rules_document = Arc::clone(document);
    let rules_getter: js::HostGetter = Arc::new(move || Ok(rule_list(&rules_document, key, &[])));
    sheet.define_accessor("cssRules", Arc::clone(&rules_getter), None);
    sheet.define_accessor("rules", rules_getter, None);
    install_rule_list_methods(&sheet, document, key, Vec::new());
    let add_document = Arc::clone(document);
    sheet.set_method(
        "addRule",
        Arc::new(move |arguments| {
            let selector = arguments.first().map(Value::to_string).unwrap_or_default();
            let block = arguments.get(1).map(Value::to_string).unwrap_or_default();
            let length = lock(&add_document)
                .sheet_rules(key)
                .map_or(0, |rules| rules.len());
            let index = match arguments.get(2) {
                None | Some(Value::Undefined) => Value::Number(length as f64),
                Some(index) => index.clone(),
            };
            insert_rule(
                &add_document,
                key,
                &[],
                &[Value::String(format!("{selector} {{ {block} }}")), index],
            )?;
            Ok(Value::Number(-1.0))
        }),
    );
    let remove_document = Arc::clone(document);
    sheet.set_method(
        "removeRule",
        Arc::new(move |arguments| delete_rule(&remove_document, key, &[], arguments)),
    );
    let disabled_document = Arc::clone(document);
    let set_disabled_document = Arc::clone(document);
    sheet.define_accessor(
        "disabled",
        Arc::new(move || {
            Ok(Value::Boolean(
                lock(&disabled_document)
                    .style_sheets
                    .disabled
                    .contains(&key),
            ))
        }),
        Some(Arc::new(move |value| {
            let disabled = truthy(&value);
            let mut locked = lock(&set_disabled_document);
            if disabled {
                locked.style_sheets.disabled.insert(key);
            } else {
                locked.style_sheets.disabled.remove(&key);
            }
            Ok(())
        })),
    );
    let media = media_list(document, key);
    let media_setter = media.clone();
    sheet.define_accessor(
        "media",
        Arc::new(move || Ok(Value::Object(media.clone()))),
        Some(Arc::new(move |value| {
            media_setter.set_property("mediaText", value)
        })),
    );
    match key {
        SheetKey::Owner(node) => {
            let href_document = Arc::clone(document);
            sheet.define_accessor(
                "href",
                Arc::new(move || {
                    let (href, fetched) = {
                        let locked = lock(&href_document);
                        let is_link = locked
                            .sheet_entry(node)
                            .is_some_and(|entry| entry.kind == OwnerKind::Link);
                        if !is_link {
                            return Ok(Value::Null);
                        }
                        (
                            locked.element_snapshot(node).and_then(|element| {
                                element.get_attribute("href").map(str::to_owned)
                            }),
                            locked
                                .owned_style_sheet(node)
                                .map(|sheet| sheet.url.clone()),
                        )
                    };
                    let Some(href) = href else {
                        return Ok(Value::Null);
                    };
                    // The URL the sheet was requested from; the fetched URL
                    // when the document has no base to resolve against.
                    let base = crate::node::base_uri(&href_document);
                    Ok(Url::parse(&base)
                        .and_then(|base| base.join(href.trim()))
                        .map(|url| url.to_string())
                        .ok()
                        .or(fetched)
                        .map_or(Value::String(href), Value::String))
                }),
                None,
            );
            let owner_document = Arc::clone(document);
            sheet.define_accessor(
                "ownerNode",
                Arc::new(move || crate::element::wrap_element(&owner_document, node)),
                None,
            );
            let title_document = Arc::clone(document);
            sheet.define_accessor(
                "title",
                Arc::new(move || {
                    Ok(lock(&title_document)
                        .element_snapshot(node)
                        .and_then(|element| element.get_attribute("title").map(str::to_owned))
                        .map_or(Value::Null, Value::String))
                }),
                None,
            );
        }
        SheetKey::Constructed(id) => {
            sheet.set_read_only("href", Value::Null);
            sheet.set_read_only("ownerNode", Value::Null);
            sheet.set_read_only("title", Value::Null);
            sheet.set_read_only("__constructedSheet", Value::Number(id as f64));
            let replace_document = Arc::clone(document);
            sheet.set_method(
                "replaceSync",
                Arc::new(move |arguments| {
                    let text = arguments.first().map(Value::to_string).unwrap_or_default();
                    replace_constructed(&replace_document, id, &text);
                    Ok(Value::Undefined)
                }),
            );
            let replace_async_document = Arc::clone(document);
            let this_sheet = sheet.downgrade();
            sheet.set_method(
                "replace",
                Arc::new(move |arguments| {
                    let text = arguments.first().map(Value::to_string).unwrap_or_default();
                    replace_constructed(&replace_async_document, id, &text);
                    Ok(crate::fetch::fulfilled(
                        this_sheet.upgrade().map_or(Value::Undefined, Value::Object),
                    ))
                }),
            );
        }
    }
    lock(document)
        .style_sheets
        .objects
        .entry(key)
        .or_insert(sheet)
        .clone()
}

/// Replaces the rules of constructed sheet `id` with those of `text`.
/// `@import` rules are dropped, as constructed sheets may not import.
fn replace_constructed(document: &SharedDocument, id: u64, text: &str) {
    let rules = split_rules(text)
        .into_iter()
        .filter(|rule| at_keyword(rule).as_deref() != Some("import"))
        .collect();
    if let Some(sheet) = lock(document).style_sheets.constructed.get_mut(&id) {
        sheet.rules = rules;
    }
}

/// The `sheet` of the `<link>` or `<style>` element `node`: its
/// `CSSStyleSheet`, or `null` when it has none now.
pub(crate) fn element_sheet(document: &SharedDocument, node: NodeID) -> Value {
    if !lock(document).sheet_exists(SheetKey::Owner(node)) {
        return Value::Null;
    }
    Value::Object(sheet_object(document, SheetKey::Owner(node)))
}

/// The value of `document.styleSheets`: the document's sheets in tree
/// order, as a fresh snapshot list.
fn style_sheet_list(document: &SharedDocument) -> Value {
    let nodes: Vec<NodeID> = lock(document)
        .sheet_entries()
        .into_iter()
        .map(|entry| entry.node)
        .collect();
    let list = Object::new();
    let sheets: Vec<Value> = nodes
        .into_iter()
        .map(|node| Value::Object(sheet_object(document, SheetKey::Owner(node))))
        .collect();
    for (index, sheet) in sheets.iter().enumerate() {
        list.set(index.to_string(), sheet.clone());
    }
    list.set("length", Value::Number(sheets.len() as f64));
    list.set_method(
        "item",
        Arc::new(move |arguments| {
            let index = match arguments.first() {
                Some(Value::Number(number)) if *number >= 0.0 => *number as usize,
                _ => return Ok(Value::Null),
            };
            Ok(sheets.get(index).cloned().unwrap_or(Value::Null))
        }),
    );
    Value::Array(list)
}

/// Installs `document.styleSheets` and `document.adoptedStyleSheets` on
/// the `document` object, and the `CSSStyleSheet` constructor in `realm`.
pub(crate) fn install_document(
    realm: &mut Realm,
    document_object: &Object,
    document: &SharedDocument,
) -> JsResult<()> {
    let list_document = Arc::clone(document);
    document_object.define_accessor(
        "styleSheets",
        Arc::new(move || Ok(style_sheet_list(&list_document))),
        None,
    );
    let adopted_document = Arc::clone(document);
    let set_adopted_document = Arc::clone(document);
    document_object.define_accessor(
        "adoptedStyleSheets",
        Arc::new(move || {
            let ids = lock(&adopted_document).style_sheets.adopted.clone();
            let list = Object::new();
            for (index, id) in ids.iter().enumerate() {
                list.set(
                    index.to_string(),
                    Value::Object(sheet_object(&adopted_document, SheetKey::Constructed(*id))),
                );
            }
            list.set("length", Value::Number(ids.len() as f64));
            Ok(Value::Array(list))
        }),
        Some(Arc::new(move |value| {
            let (Value::Array(list) | Value::Object(list)) = value else {
                return Err(js::JsError::new(
                    "TypeError: adoptedStyleSheets must be an array of CSSStyleSheet objects",
                ));
            };
            let length = match list.get("length") {
                Some(Value::Number(length)) if length >= 0.0 => length as usize,
                _ => 0,
            };
            let mut ids = Vec::with_capacity(length);
            for index in 0..length {
                match list.get(&index.to_string()) {
                    Some(Value::Object(sheet)) => match sheet.get("__constructedSheet") {
                        Some(Value::Number(id)) => ids.push(id as u64),
                        _ => {
                            return Err(thrown_exception(
                                "NotAllowedError",
                                "Only constructed style sheets can be adopted.",
                            ));
                        }
                    },
                    _ => {
                        return Err(js::JsError::new(
                            "TypeError: adoptedStyleSheets must hold CSSStyleSheet objects",
                        ));
                    }
                }
            }
            lock(&set_adopted_document).style_sheets.adopted = ids;
            Ok(())
        })),
    );
    let constructor_document = Arc::clone(document);
    let construct: js::HostFunction = Arc::new(move |arguments| {
        let media = match arguments.first() {
            Some(Value::Object(options)) => match options.get("media") {
                Some(Value::String(media)) => media,
                Some(Value::Object(list)) => list
                    .get("mediaText")
                    .map(|value| value.to_string())
                    .unwrap_or_default(),
                _ => String::new(),
            },
            _ => String::new(),
        };
        let disabled = match arguments.first() {
            Some(Value::Object(options)) => {
                options.get("disabled").is_some_and(|value| truthy(&value))
            }
            _ => false,
        };
        let id = {
            let mut locked = lock(&constructor_document);
            let state = &mut locked.style_sheets;
            let id = state.next_constructed;
            state.next_constructed += 1;
            state.constructed.insert(
                id,
                ConstructedSheet {
                    rules: Vec::new(),
                    media,
                },
            );
            if disabled {
                state.disabled.insert(SheetKey::Constructed(id));
            }
            id
        };
        Ok(Value::Object(sheet_object(
            &constructor_document,
            SheetKey::Constructed(id),
        )))
    });
    let constructor =
        js::Function::from_host_constructor("CSSStyleSheet", Arc::clone(&construct), construct);
    realm.register_global_value("CSSStyleSheet", Value::Function(constructor.clone()))?;
    if let Some(Value::Object(window)) = realm.registered_global_value("window") {
        window.set("CSSStyleSheet", Value::Function(constructor));
    }
    crate::cssom_interfaces::register(realm)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_split_at_top_level_blocks_and_statements() {
        let rules = split_rules(
            "@import url(a.css);\n/* c { } */ a { color: red } @media print { b { x: '}' } }\nc{d:e",
        );
        assert_eq!(
            rules,
            [
                "@import url(a.css);",
                "a { color: red }",
                "@media print { b { x: '}' } }",
                "c{d:e}",
            ]
        );
    }

    #[test]
    fn nested_rule_lists_can_be_edited_by_path() {
        let mut rules = split_rules("a{} @media screen { b {} c {} }");
        edit_rules(&mut rules, &[1], |children| children.remove(0)).unwrap();
        assert_eq!(rules[1], "@media screen {\nc {}\n}");
        assert_eq!(rule_at(&rules, &[1, 0]).as_deref(), Some("c {}"));
        edit_rules(&mut rules, &[], |list| list.insert(0, "z{}".into())).unwrap();
        assert_eq!(rules[0], "z{}");
        assert!(edit_rules(&mut rules, &[0], |_| ()).is_none());
    }

    #[test]
    fn media_conditions_skip_all_and_reject_block_characters() {
        assert_eq!(stylesheet_media_condition(Some(" ALL ")), None);
        assert_eq!(stylesheet_media_condition(Some("")), None);
        assert_eq!(
            stylesheet_media_condition(Some("print")).as_deref(),
            Some("print")
        );
        assert_eq!(
            stylesheet_media_condition(Some("x{")).as_deref(),
            Some("not all")
        );
    }

    fn realm_with(document: Document) -> Realm {
        let mut realm = Realm::new();
        crate::register_window(&mut realm).unwrap();
        crate::register_document(&mut realm, document).unwrap();
        realm
    }

    fn eval(realm: &Realm, script: &str) -> Value {
        realm
            .evaluate_script(script)
            .unwrap_or_else(|error| panic!("{script}: {error:?}"))
    }

    #[test]
    fn a_print_link_switched_to_all_applies_its_sheet() {
        let source = html::parse_raw_html(
            "<link id=l rel=stylesheet media=print href=s.css><p id=p>text</p>",
        );
        let link = source.get_element_by_id("l").unwrap();
        let mut document = Document::from_html_document(&source);
        document.set_owned_style_sheet(
            link,
            OwnedStyleSheet {
                url: "https://example.test/s.css".into(),
                sources: vec!["#p { color: rgb(1, 2, 3) }".into()],
            },
        );
        assert_eq!(
            document.style_sheet_sources(),
            ["@media print {\n#p { color: rgb(1, 2, 3) }\n}"]
        );
        let realm = realm_with(document);
        assert_eq!(
            eval(
                &realm,
                "var p = document.getElementById('p'); var l = document.getElementById('l');\
                 var before = getComputedStyle(p).color;\
                 l.media = 'all';\
                 [before === 'rgb(1, 2, 3)', getComputedStyle(p).color, l.sheet.href,\
                  l.sheet.ownerNode === l, l.sheet === l.sheet].join()"
            ),
            Value::String("false,rgb(1, 2, 3),https://example.test/s.css,true,true".into())
        );
        assert_eq!(
            eval(
                &realm,
                "l.disabled = true; var off = l.sheet === null && getComputedStyle(p).color !== 'rgb(1, 2, 3)';\
                 l.disabled = false; l.sheet.disabled = true;\
                 var flagged = getComputedStyle(p).color !== 'rgb(1, 2, 3)';\
                 l.sheet.disabled = false; off && flagged && getComputedStyle(p).color === 'rgb(1, 2, 3)'"
            ),
            Value::Boolean(true)
        );
    }

    #[test]
    fn inserted_and_edited_style_elements_restyle() {
        let realm = realm_with(Document::from_html_document(&html::parse_raw_html(
            "<html><head><style id=s>#p { color: red }</style></head><body><p id=p>text</p></body></html>",
        )));
        assert_eq!(
            eval(
                &realm,
                "var p = document.getElementById('p'); var s = document.getElementById('s');\
                 var colors = [getComputedStyle(p).color];\
                 var added = document.createElement('style'); added.textContent = '#p { color: blue }';\
                 p.parentNode.appendChild(added); colors.push(getComputedStyle(p).color);\
                 added.textContent = '#p { color: green }'; colors.push(getComputedStyle(p).color);\
                 added.remove(); colors.push(getComputedStyle(p).color);\
                 s.media = 'print'; colors.push(getComputedStyle(p).color === 'red');\
                 colors.join('|')"
            ),
            Value::String("red|blue|green|red|false".into())
        );
    }

    #[test]
    fn cssom_rules_can_be_read_inserted_edited_and_deleted() {
        let realm = realm_with(Document::from_html_document(&html::parse_raw_html(
            "<style>#p { color: red } @media screen { #p { margin-top: 3px } }</style><p id=p>text</p>",
        )));
        assert_eq!(
            eval(
                &realm,
                "var p = document.getElementById('p'); var sheet = document.styleSheets[0];\
                 var out = [document.styleSheets.length, sheet.cssRules.length,\
                   sheet.cssRules[0].selectorText, sheet.cssRules[0].style.color,\
                   sheet.cssRules[1].type, sheet.cssRules[1].cssRules[0].style.marginTop];\
                 sheet.insertRule('#p { color: blue }', 2); out.push(getComputedStyle(p).color);\
                 sheet.cssRules[0].style.setProperty('background-color', 'yellow');\
                 out.push(getComputedStyle(p).backgroundColor);\
                 sheet.deleteRule(2); out.push(getComputedStyle(p).color);\
                 sheet.cssRules[1].insertRule('#p { margin-left: 4px }', 0);\
                 out.push(getComputedStyle(p).marginLeft);\
                 sheet.cssRules[0].selectorText = '#nothing'; out.push(getComputedStyle(p).color === 'red');\
                 try { sheet.insertRule('#p { }', 99); } catch (e) { out.push(e.name); }\
                 try { sheet.insertRule('not a rule'); } catch (e) { out.push(e.name); }\
                 out.join('|')"
            ),
            Value::String(
                "1|2|#p|red|4|3px|blue|yellow|red|4px|false|IndexSizeError|SyntaxError".into()
            )
        );
    }

    #[test]
    fn constructed_sheets_apply_once_adopted() {
        let realm = realm_with(Document::from_html_document(&html::parse_raw_html(
            "<p id=p>text</p>",
        )));
        assert_eq!(
            eval(
                &realm,
                "var p = document.getElementById('p'); var sheet = new CSSStyleSheet();\
                 sheet.replaceSync('#p { color: rgb(9, 8, 7) }');\
                 var before = getComputedStyle(p).color;\
                 document.adoptedStyleSheets = [sheet];\
                 [before === 'rgb(9, 8, 7)', getComputedStyle(p).color,\
                  document.adoptedStyleSheets.length, document.styleSheets.length].join()"
            ),
            Value::String("false,rgb(9, 8, 7),1,0".into())
        );
    }

    #[test]
    fn match_media_agrees_with_the_cascade_media_queries() {
        let mut realm = Realm::new();
        crate::register_window_with_url_device_pixel_ratio_and_viewport(
            &mut realm,
            "https://example.test/",
            2.0,
            Some(crate::ViewportSize {
                width: 800,
                height: 600,
            }),
        )
        .unwrap();
        assert_eq!(
            eval(
                &realm,
                "['print', 'screen and (min-width: 700px)', '(min-aspect-ratio: 4/3)',\
                  '(-webkit-min-device-pixel-ratio: 2)', '(max-width: 50em)', 'not print',\
                  '(hover: hover)', '(prefers-color-scheme: dark)']\
                   .map(function (q) { return matchMedia(q).matches; }).join()"
            ),
            Value::String("false,true,true,true,true,true,true,false".into())
        );
    }

    #[test]
    fn computed_style_reads_cascaded_and_initial_values() {
        let realm = realm_with(Document::from_html_document(&html::parse_raw_html(
            "<style>#p { z-index: 3 }</style><p id=p>text</p>",
        )));
        assert_eq!(
            eval(
                &realm,
                "var s = getComputedStyle(document.getElementById('p'));\
                 [s.zIndex, s.visibility, s.getPropertyValue('position'), typeof s.getPropertyValue,\
                  s.length > 0, s.notAProperty].join()"
            ),
            Value::String("3,visible,static,function,true,".into())
        );
    }

    #[test]
    fn fixed_style_sheets_replace_the_document_sheets() {
        let mut document = Document::from_html_document(&html::parse_raw_html(
            "<style>p { color: red }</style><p>text</p>",
        ));
        assert!(document.uses_document_style_sheets());
        document.use_fixed_style_sheets(vec!["p { color: blue }".into()]);
        assert!(!document.uses_document_style_sheets());
        assert_eq!(document.style_sheet_sources(), ["p { color: blue }"]);
    }
}
