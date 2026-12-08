//! Reads snapshots of the DOM for MCP tools: readable text, links, element
//! summaries, and element lookup by selector or visible text.
//!
//! Every function takes an [`HTMLDocument`] snapshot, usually from
//! [`crate::BrowserBackend::document`], and only considers nodes connected to
//! the document root; nodes scripts removed stay in the arena but are skipped.
//! Visibility comes from markup alone (`hidden`, `<head>`, `<script>`, ...);
//! CSS such as `display: none` is not applied because the snapshot is not
//! styled.

use std::fmt;

use html::{ElementData, HTMLDocument, NodeID, NodeKind};
use net::Url;

/// Elements whose content is never visible text.
const NON_RENDERED: &[&str] = &[
    "head", "script", "style", "noscript", "template", "title", "meta", "link", "iframe", "object",
    "svg", "math",
];

/// Elements that start and end their own line in readable text.
const BLOCKS: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "body",
    "dd",
    "details",
    "dialog",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "header",
    "hgroup",
    "hr",
    "html",
    "legend",
    "li",
    "main",
    "menu",
    "nav",
    "ol",
    "option",
    "section",
    "summary",
    "table",
    "tbody",
    "tfoot",
    "thead",
    "tr",
    "ul",
];

/// Blocks separated from their neighbors by a blank line.
const PARAGRAPHS: &[&str] = &["p", "pre", "h1", "h2", "h3", "h4", "h5", "h6"];

/// Attributes worth showing in an [`ElementSummary`], in display order.
const SUMMARY_ATTRIBUTES: &[&str] = &[
    "id",
    "class",
    "name",
    "type",
    "role",
    "href",
    "src",
    "alt",
    "title",
    "aria-label",
    "placeholder",
    "value",
    "action",
    "method",
    "for",
    "checked",
    "selected",
    "disabled",
];

/// Returns the element data of `id`, or `None` for other node kinds.
pub fn element(document: &HTMLDocument, id: NodeID) -> Option<&ElementData> {
    match document.get_node(id)?.get_kind() {
        NodeKind::Element(element) => Some(element),
        _ => None,
    }
}

/// Returns the value of the attribute `name` (ASCII case-insensitive).
pub fn attribute<'a>(element: &'a ElementData, name: &str) -> Option<&'a str> {
    element
        .get_attributes()
        .iter()
        .find(|attribute| attribute.get_name().eq_ignore_ascii_case(name))
        .map(|attribute| attribute.get_value().as_str())
}

/// The element's lowercase tag name.
fn tag(element: &ElementData) -> String {
    element.get_name().to_ascii_lowercase()
}

/// Whether markup alone hides `element` and its subtree.
fn hidden(element: &ElementData) -> bool {
    let name = tag(element);
    NON_RENDERED.contains(&name.as_str())
        || attribute(element, "hidden").is_some()
        || (name == "input"
            && attribute(element, "type").is_some_and(|kind| kind.eq_ignore_ascii_case("hidden")))
}

/// Every node connected to the document root, in tree order (pre-order).
pub fn connected_nodes(document: &HTMLDocument) -> Vec<NodeID> {
    let mut order = Vec::new();
    let mut stack = vec![*document.get_root()];
    while let Some(id) = stack.pop() {
        let Some(node) = document.get_node(id) else {
            continue;
        };
        order.push(id);
        stack.extend(node.get_children().iter().rev().copied());
    }
    order
}

/// Whether `id` is connected to the document root.
pub fn is_connected(document: &HTMLDocument, id: NodeID) -> bool {
    let root = *document.get_root();
    let mut current = Some(id);
    // A parent cycle cannot happen in a well-formed tree; the bound keeps a
    // corrupted one from hanging the server.
    for _ in 0..=document.get_nodes_count() {
        match current {
            Some(node) if node == root => return true,
            Some(node) => current = document.get_node(node).and_then(|n| n.get_parent()),
            None => return false,
        }
    }
    false
}

/// The document title: the text of the first `<title>`, with whitespace
/// collapsed. `None` when there is no title or it is blank.
pub fn title(document: &HTMLDocument) -> Option<String> {
    connected_nodes(document)
        .into_iter()
        .find(|&id| element(document, id).is_some_and(|element| tag(element) == "title"))
        .and_then(|id| document.text_content(id))
        .map(|text| collapse_whitespace(&text))
        .filter(|text| !text.is_empty())
}

/// Collapses runs of whitespace to single spaces and trims the ends.
pub fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Returns at most `max_chars` characters of `text`, and whether it was cut.
pub fn truncate(text: &str, max_chars: usize) -> (&str, bool) {
    match text.char_indices().nth(max_chars) {
        Some((end, _)) => (&text[..end], true),
        None => (text, false),
    }
}

/// Builds readable text the way a reader sees a page: one line per block,
/// blank lines between paragraphs, collapsed inline whitespace.
#[derive(Default)]
struct TextBuilder {
    output: String,
    pending_space: bool,
}

impl TextBuilder {
    fn at_line_start(&self) -> bool {
        self.output.is_empty() || self.output.ends_with('\n')
    }

    fn inline(&mut self, text: &str) {
        if text.starts_with(char::is_whitespace) {
            self.pending_space = true;
        }
        for word in text.split_whitespace() {
            if self.pending_space && !self.at_line_start() {
                self.output.push(' ');
            }
            self.output.push_str(word);
            self.pending_space = true;
        }
        self.pending_space =
            text.ends_with(char::is_whitespace) || (self.pending_space && text.trim().is_empty());
    }

    fn preformatted(&mut self, text: &str) {
        if self.pending_space && !self.at_line_start() {
            self.output.push(' ');
        }
        self.output.push_str(text);
        self.pending_space = false;
    }

    fn trim_trailing_spaces(&mut self) {
        let trimmed = self.output.trim_end_matches([' ', '\t']).len();
        self.output.truncate(trimmed);
        self.pending_space = false;
    }

    fn line_break(&mut self) {
        self.trim_trailing_spaces();
        self.output.push('\n');
    }

    fn block_break(&mut self, blank_line: bool) {
        self.trim_trailing_spaces();
        if self.output.is_empty() {
            return;
        }
        let wanted = if blank_line { "\n\n" } else { "\n" };
        while !self.output.ends_with(wanted) {
            self.output.push('\n');
        }
    }

    fn finish(self) -> String {
        let mut result = String::with_capacity(self.output.len());
        let mut newlines = 0;
        for character in self.output.trim().chars() {
            if character == '\n' {
                newlines += 1;
                if newlines > 2 {
                    continue;
                }
            } else {
                newlines = 0;
            }
            result.push(character);
        }
        result
    }
}

fn write_text(document: &HTMLDocument, id: NodeID, pre: bool, out: &mut TextBuilder) {
    let Some(node) = document.get_node(id) else {
        return;
    };
    match node.get_kind() {
        NodeKind::Text(text) if pre => out.preformatted(text),
        NodeKind::Text(text) => out.inline(text),
        NodeKind::Document | NodeKind::DocumentFragment => {
            for &child in node.get_children() {
                write_text(document, child, pre, out);
            }
        }
        NodeKind::Element(element) => {
            if hidden(element) {
                return;
            }
            let name = tag(element);
            match name.as_str() {
                "br" => return out.line_break(),
                "img" => {
                    if let Some(alt) = attribute(element, "alt").map(collapse_whitespace)
                        && !alt.is_empty()
                    {
                        out.inline(&format!(" [image: {alt}] "));
                    }
                    return;
                }
                "input" => {
                    let kind = attribute(element, "type").unwrap_or("text");
                    if ["submit", "button", "reset"]
                        .iter()
                        .any(|button| kind.eq_ignore_ascii_case(button))
                        && let Some(value) = attribute(element, "value")
                    {
                        out.inline(&format!(" [{}] ", collapse_whitespace(value)));
                    }
                    return;
                }
                _ => {}
            }
            let paragraph = PARAGRAPHS.contains(&name.as_str());
            let block = paragraph || BLOCKS.contains(&name.as_str());
            if block {
                out.block_break(paragraph);
            }
            if let Some(level) = name
                .strip_prefix('h')
                .and_then(|level| level.parse::<usize>().ok())
                .filter(|level| (1..=6).contains(level))
            {
                out.inline(&format!("{} ", "#".repeat(level)));
            } else if name == "li" {
                out.inline("- ");
            } else if matches!(name.as_str(), "td" | "th") {
                out.inline(" | ");
            }
            let pre = pre || matches!(name.as_str(), "pre" | "textarea");
            for &child in node.get_children() {
                write_text(document, child, pre, out);
            }
            if block {
                out.block_break(paragraph);
            }
        }
        _ => {}
    }
}

/// The page's visible text: one line per block element, blank lines between
/// paragraphs and headings, Markdown-style `#` heading markers and `- ` list
/// bullets, and `[image: alt]` for images with alternative text.
pub fn readable_text(document: &HTMLDocument) -> String {
    let mut out = TextBuilder::default();
    write_text(document, *document.get_root(), false, &mut out);
    out.finish()
}

/// The visible text inside `id` on one line, with whitespace collapsed.
pub fn node_text(document: &HTMLDocument, id: NodeID) -> String {
    let mut out = TextBuilder::default();
    write_text(document, id, false, &mut out);
    collapse_whitespace(&out.finish())
}

/// Returns connected elements matching a CSS selector list, in tree order.
///
/// Uses the engine's `querySelectorAll`, so combinators, attribute
/// selectors, and pseudo-classes are supported. A selector the CSS engine
/// cannot parse is rejected with an error message.
pub fn select(document: &HTMLDocument, selector: &str) -> Result<Vec<NodeID>, String> {
    webapis::Document::from_html_document(document)
        .query_selector_all(selector)
        .map_err(|error| format!("unsupported or invalid selector {selector:?}: {error:?}"))
}

/// Whether an element is something users click: links, buttons, form
/// controls, summaries, and elements with a click role or handler.
fn clickable(element: &ElementData) -> bool {
    let name = tag(element);
    match name.as_str() {
        "a" => attribute(element, "href").is_some(),
        "button" | "summary" | "label" | "option" | "select" | "textarea" => true,
        "input" => true,
        _ => {
            attribute(element, "onclick").is_some()
                || attribute(element, "role").is_some_and(|role| {
                    ["button", "link", "tab", "menuitem", "checkbox", "radio"]
                        .iter()
                        .any(|clickable| role.eq_ignore_ascii_case(clickable))
                })
        }
    }
}

/// The text an assistant would use to name an element: its visible text, or
/// for controls without text, `aria-label`, `value`, `alt`, or `title`.
pub fn label(document: &HTMLDocument, id: NodeID) -> String {
    let text = node_text(document, id);
    if !text.is_empty() {
        return text;
    }
    element(document, id)
        .and_then(|element| {
            ["aria-label", "value", "alt", "title", "placeholder"]
                .iter()
                .find_map(|name| attribute(element, name))
        })
        .map(collapse_whitespace)
        .unwrap_or_default()
}

/// Finds elements by the text a user reads on them, best match first.
///
/// Matching is case-insensitive with whitespace collapsed. Results come in
/// four tiers, each in document order: clickable elements (links, buttons,
/// inputs, `role="button"`, ...) whose [`label`] equals `needle`, clickable
/// elements whose label contains it, then other elements whose text equals
/// it, then other elements whose text contains it. The last two tiers keep
/// only the innermost match, so text on a plain `<div>` with a script
/// listener is found once rather than once per ancestor.
pub fn find_by_text(document: &HTMLDocument, needle: &str) -> Vec<NodeID> {
    let needle = collapse_whitespace(needle).to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    let mut tiers: [Vec<NodeID>; 4] = Default::default();
    for id in visible_elements(document) {
        let Some(data) = element(document, id) else {
            continue;
        };
        let text = label(document, id).to_lowercase();
        let exact = text == needle;
        if !exact && !text.contains(&needle) {
            continue;
        }
        let tier = match (clickable(data), exact) {
            (true, true) => 0,
            (true, false) => 1,
            (false, true) => 2,
            (false, false) => 3,
        };
        tiers[tier].push(id);
    }
    for tier in &mut tiers[2..] {
        let plain = std::mem::take(tier);
        *tier = plain
            .iter()
            .copied()
            .filter(|&candidate| {
                !plain
                    .iter()
                    .any(|&other| other != candidate && has_ancestor(document, other, candidate))
            })
            .collect();
    }
    let mut found = Vec::new();
    for id in tiers.into_iter().flatten() {
        if !found.contains(&id) {
            found.push(id);
        }
    }
    found
}

/// Whether `ancestor` is a proper ancestor of `id`.
fn has_ancestor(document: &HTMLDocument, id: NodeID, ancestor: NodeID) -> bool {
    let mut current = document.get_node(id).and_then(|node| node.get_parent());
    while let Some(node) = current {
        if node == ancestor {
            return true;
        }
        current = document.get_node(node).and_then(|n| n.get_parent());
    }
    false
}

/// Connected elements that markup does not hide, in tree order.
fn visible_elements(document: &HTMLDocument) -> Vec<NodeID> {
    let mut order = Vec::new();
    let mut stack = vec![*document.get_root()];
    while let Some(id) = stack.pop() {
        let Some(node) = document.get_node(id) else {
            continue;
        };
        if let NodeKind::Element(data) = node.get_kind() {
            if hidden(data) {
                continue;
            }
            order.push(id);
        }
        stack.extend(node.get_children().iter().rev().copied());
    }
    order
}

/// A one-line description of an element for tool output.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ElementSummary {
    /// The node ID tools accept to address this element again. Valid until
    /// the next navigation.
    pub node_id: usize,
    /// Lowercase tag name.
    pub tag: String,
    /// Notable attributes as `(name, value)`, such as `id`, `class`, `href`,
    /// `type`, and `value`, in a fixed order. Long values are shortened.
    pub attributes: Vec<(String, String)>,
    /// The element's [`label`], shortened to the requested length.
    pub text: String,
}

impl fmt::Display for ElementSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[node {}] <{}", self.node_id, self.tag)?;
        for (name, value) in &self.attributes {
            if value.is_empty() {
                write!(f, " {name}")?;
            } else {
                write!(f, " {name}=\"{}\"", value.replace('"', "&quot;"))?;
            }
        }
        f.write_str(">")?;
        if !self.text.is_empty() {
            write!(f, " {}", self.text)?;
        }
        Ok(())
    }
}

/// Describes element `id`, with its text cut to `max_text` characters.
/// `None` when `id` is not an element.
pub fn summarize(document: &HTMLDocument, id: NodeID, max_text: usize) -> Option<ElementSummary> {
    let data = element(document, id)?;
    let attributes = SUMMARY_ATTRIBUTES
        .iter()
        .filter_map(|name| {
            attribute(data, name).map(|value| {
                let (short, cut) = truncate(value, 120);
                let value = if cut {
                    format!("{short}…")
                } else {
                    short.to_owned()
                };
                ((*name).to_owned(), value)
            })
        })
        .collect();
    let text = label(document, id);
    let (short, cut) = truncate(&text, max_text);
    Some(ElementSummary {
        node_id: id.get(),
        tag: tag(data),
        attributes,
        text: if cut {
            format!("{short}…")
        } else {
            short.to_owned()
        },
    })
}

/// The URL relative links resolve against: the first `<base href>` resolved
/// against `document_url`, or `document_url` itself.
pub fn base_url(document: &HTMLDocument, document_url: Option<&str>) -> Option<Url> {
    let document_url = document_url.and_then(|url| Url::parse(url).ok());
    let base_href = connected_nodes(document).into_iter().find_map(|id| {
        element(document, id)
            .filter(|element| tag(element) == "base")
            .and_then(|element| attribute(element, "href"))
            .map(str::to_owned)
    });
    match (base_href, document_url) {
        (Some(href), Some(url)) => url.join(href.trim()).ok().or(Some(url)),
        (Some(href), None) => Url::parse(href.trim()).ok(),
        (None, url) => url,
    }
}

/// Resolves `href` against `base`, or returns it unchanged when it cannot be
/// resolved.
pub fn resolve(base: Option<&Url>, href: &str) -> String {
    let href = href.trim();
    base.and_then(|base| base.join(href).ok())
        .or_else(|| Url::parse(href).ok())
        .map_or_else(|| href.to_owned(), |url| url.to_string())
}

/// Whether URL `next` differs from `current` only in its fragment, so going
/// there scrolls within the document instead of loading a new one. `false`
/// when either is not a valid URL.
pub fn same_document(current: &str, next: &str) -> bool {
    let (Ok(mut current), Ok(mut next)) = (Url::parse(current), Url::parse(next)) else {
        return false;
    };
    current.set_fragment(None);
    next.set_fragment(None);
    current == next
}

/// A hyperlink on the page.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Link {
    /// Node ID of the `<a>` element.
    pub node_id: usize,
    /// The link's [`label`].
    pub text: String,
    /// The absolute destination URL.
    pub href: String,
}

/// Every visible `<a href>` on the page, in document order, with absolute
/// URLs. `javascript:` links are skipped because they have no destination.
pub fn links(document: &HTMLDocument, document_url: Option<&str>) -> Vec<Link> {
    let base = base_url(document, document_url);
    visible_elements(document)
        .into_iter()
        .filter_map(|id| {
            let data = element(document, id)?;
            if tag(data) != "a" {
                return None;
            }
            let href = attribute(data, "href")?.trim();
            if href.is_empty()
                || href
                    .get(..11)
                    .is_some_and(|scheme| scheme.eq_ignore_ascii_case("javascript:"))
            {
                return None;
            }
            Some(Link {
                node_id: id.get(),
                text: label(document, id),
                href: resolve(base.as_ref(), href),
            })
        })
        .collect()
}

/// The `href` of the nearest `<a href>` at or above `id`, resolved to an
/// absolute URL. `None` when the element is not inside a link or the link is
/// a `javascript:` URL.
pub fn enclosing_link(
    document: &HTMLDocument,
    id: NodeID,
    document_url: Option<&str>,
) -> Option<String> {
    let mut current = Some(id);
    while let Some(node) = current {
        if let Some(data) = element(document, node)
            && tag(data) == "a"
            && let Some(href) = attribute(data, "href")
        {
            let href = href.trim();
            if href
                .get(..11)
                .is_some_and(|scheme| scheme.eq_ignore_ascii_case("javascript:"))
            {
                return None;
            }
            let base = base_url(document, document_url);
            return Some(resolve(base.as_ref(), href));
        }
        current = document.get_node(node).and_then(|n| n.get_parent());
    }
    None
}

/// The form controls on the page (`input`, `select`, `textarea`, `button`),
/// so an assistant can see what can be filled in.
pub fn form_controls(document: &HTMLDocument) -> Vec<NodeID> {
    connected_nodes(document)
        .into_iter()
        .filter(|&id| {
            element(document, id).is_some_and(|element| {
                matches!(
                    tag(element).as_str(),
                    "input" | "select" | "textarea" | "button"
                ) && !(tag(element) == "input"
                    && attribute(element, "type")
                        .is_some_and(|kind| kind.eq_ignore_ascii_case("hidden")))
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(source: &str) -> HTMLDocument {
        html::parse_raw_html(source)
    }

    #[test]
    fn readable_text_formats_blocks_headings_and_lists() {
        let document = parse(
            "<html><head><title> My   Page </title><style>p{}</style></head><body>\
             <h1>Hello <em>world</em></h1><p>First   paragraph\nwraps.</p>\
             <ul><li>One</li><li>Two</li></ul><div>Line<br>break</div>\
             <script>var hidden = 1;</script><p hidden>secret</p>\
             <img alt='A cat'><input type='submit' value='Send'></body></html>",
        );
        assert_eq!(title(&document).as_deref(), Some("My Page"));
        assert_eq!(
            readable_text(&document),
            "# Hello world\n\nFirst paragraph wraps.\n\n- One\n- Two\nLine\nbreak\n[image: A cat] [Send]"
        );
    }

    #[test]
    fn readable_text_keeps_preformatted_whitespace() {
        let document = parse("<body><pre>a  b\n  c</pre></body>");
        assert_eq!(readable_text(&document), "a  b\n  c");
    }

    #[test]
    fn links_resolve_against_the_document_and_base_urls() {
        let document = parse(
            "<body><a href='/about'>About <b>us</b></a><a href='javascript:void 0'>JS</a>\
             <a href='#top'>Top</a><a hidden href='/secret'>Hidden</a></body>",
        );
        let found = links(&document, Some("https://example.com/dir/page"));
        let hrefs: Vec<_> = found.iter().map(|link| link.href.as_str()).collect();
        assert_eq!(
            hrefs,
            [
                "https://example.com/about",
                "https://example.com/dir/page#top"
            ]
        );
        assert_eq!(found[0].text, "About us");

        let based = parse("<head><base href='https://cdn.test/x/'></head><a href='y'>y</a>");
        assert_eq!(
            links(&based, Some("https://example.com/"))[0].href,
            "https://cdn.test/x/y"
        );
    }

    #[test]
    fn find_by_text_prefers_clickable_and_exact_matches() {
        let document = parse(
            "<body><div><span>Sign in</span></div><p>Please sign in to continue</p>\
             <a href='/login'>Sign in now</a><button>sign in</button></body>",
        );
        let found: Vec<_> = find_by_text(&document, "Sign  In")
            .into_iter()
            .map(|id| element(&document, id).unwrap().get_name().clone())
            .collect();
        // Exact clickable, partial clickable, innermost exact, then partial.
        assert_eq!(found, ["button", "a", "span", "p"]);
        assert!(find_by_text(&document, "nothing here").is_empty());
        assert!(find_by_text(&document, "   ").is_empty());
    }

    #[test]
    fn enclosing_link_walks_up_from_nested_content() {
        let document = parse("<body><a href='next.html'><span id='inner'>Go</span></a></body>");
        let inner = document.get_element_by_id("inner").unwrap();
        assert_eq!(
            enclosing_link(&document, inner, Some("http://site.test/a/b")).as_deref(),
            Some("http://site.test/a/next.html")
        );
        let body = select(&document, "body").unwrap()[0];
        assert_eq!(enclosing_link(&document, body, None), None);
    }

    #[test]
    fn summaries_show_ids_attributes_and_short_text() {
        let document = parse("<body><a id='home' class='nav' href='/'>Home page link</a></body>");
        let node = select(&document, "a.nav").unwrap()[0];
        let summary = summarize(&document, node, 4).unwrap();
        assert_eq!(
            summary.to_string(),
            format!(
                "[node {}] <a id=\"home\" class=\"nav\" href=\"/\"> Home…",
                node.get()
            )
        );
    }

    #[test]
    fn select_matches_combinators_and_reports_invalid_selectors() {
        let document = parse("<body><p>x</p></body>");
        assert_eq!(select(&document, "body > p").unwrap().len(), 1);
        assert_eq!(select(&document, "p").unwrap().len(), 1);
        assert!(select(&document, "p[").is_err());
    }

    #[test]
    fn form_controls_skip_hidden_inputs() {
        let document = parse(
            "<form><input type='hidden' name='t'><input name='q'><select></select>\
             <textarea></textarea><button>Go</button></form>",
        );
        assert_eq!(form_controls(&document).len(), 4);
    }

    #[test]
    fn same_document_ignores_only_the_fragment() {
        assert!(same_document(
            "https://a.test/p#one",
            "https://a.test/p#two"
        ));
        assert!(same_document("https://a.test/p", "https://a.test/p#x"));
        assert!(!same_document("https://a.test/p", "https://a.test/q#x"));
        assert!(!same_document("not a url", "https://a.test/"));
    }

    #[test]
    fn truncate_respects_character_boundaries() {
        assert_eq!(truncate("héllo", 2), ("hé", true));
        assert_eq!(truncate("hi", 5), ("hi", false));
    }
}
