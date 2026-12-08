use crate::{Attribute, ElementData, HTMLDocument, Namespace, NodeID, NodeKind};

use super::{escape_characters::decode_html_entities, shared::OpenElement};

pub(super) fn can_parse(raw: &str, cursor: usize, open: usize, tag: Option<&str>) -> bool {
    cursor == open
        && raw[open + 1..]
            .chars()
            .next()
            .is_some_and(|character| character.is_ascii_alphabetic())
        && tag.is_some()
}

pub(super) fn parse(
    raw: &str,
    open: usize,
    close: usize,
    document: &mut HTMLDocument,
    stack: &mut Vec<OpenElement>,
    root: NodeID,
) -> usize {
    let tag = raw[open + 1..close].trim();
    let self_closing = tag.ends_with('/');
    let (name, attributes) = parse_start_tag(tag.trim_end_matches('/').trim());
    if name.is_empty() {
        log::debug!("ignoring tag with empty name at byte {open}");
        return close + 1;
    }
    let namespace = match name.as_str() {
        "svg" => Namespace::Svg,
        "math" => Namespace::MathMl,
        _ if stack.iter().any(|element| element.is_svg) => Namespace::Svg,
        _ => Namespace::Html,
    };
    if namespace == Namespace::Html {
        apply_start_tag_rules(document, stack, root, &name);
    }
    log::trace!(
        "start tag <{name}> at byte {open} ({} attributes, self_closing={self_closing})",
        attributes.len()
    );
    let id = document.push_node(NodeKind::Element(ElementData::new(
        name.clone(),
        namespace,
        attributes,
    )));
    document.append_child(current_parent(stack, root), id);
    let content_start = close + 1;
    if namespace == Namespace::Html
        && let Some(kind) = text_only_kind(&name)
    {
        let (text_end, next) = raw_text_end(raw, content_start, &name);
        let text = &raw[content_start..text_end];
        if !text.is_empty() {
            log::trace!("{kind:?} text of <{name}> at bytes {content_start}..{text_end}");
            let text = match kind {
                TextOnly::Raw => text.to_owned(),
                TextOnly::EscapableRaw => decode_html_entities(text, false),
            };
            let text_id = document.push_node(NodeKind::Text(text));
            document.append_child(id, text_id);
        }
        return next;
    }
    if !self_closing && !is_void_element(&name) {
        stack.push(OpenElement {
            id,
            name,
            is_svg: namespace == Namespace::Svg,
        });
    }
    content_start
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextOnly {
    Raw,
    EscapableRaw,
}

fn text_only_kind(name: &str) -> Option<TextOnly> {
    match name {
        "script" | "style" | "xmp" | "iframe" | "noembed" | "noframes" | "noscript" => {
            Some(TextOnly::Raw)
        }
        "title" | "textarea" => Some(TextOnly::EscapableRaw),
        _ => None,
    }
}

fn raw_text_end(raw: &str, start: usize, name: &str) -> (usize, usize) {
    let bytes = raw.as_bytes();
    let mut search = start;
    while let Some(relative) = raw[search..].find("</") {
        let tag_start = search + relative;
        let name_start = tag_start + 2;
        let name_end = name_start + name.len();
        let named = bytes
            .get(name_start..name_end)
            .is_some_and(|candidate| candidate.eq_ignore_ascii_case(name.as_bytes()));
        let delimited = matches!(
            bytes.get(name_end),
            None | Some(b'>' | b'/' | b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')
        );
        if named && delimited {
            let after = raw[name_end..]
                .find('>')
                .map_or(raw.len(), |relative| name_end + relative + 1);
            return (tag_start, after);
        }
        search = name_start;
    }
    (raw.len(), raw.len())
}

const CLOSES_P: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "center",
    "details",
    "dialog",
    "dir",
    "div",
    "dl",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hgroup",
    "hr",
    "listing",
    "main",
    "menu",
    "nav",
    "ol",
    "p",
    "plaintext",
    "pre",
    "search",
    "section",
    "summary",
    "table",
    "ul",
    "li",
    "dd",
    "dt",
    "xmp",
];

const DEFAULT_SCOPE: &[&str] = &[
    "applet", "caption", "html", "table", "td", "th", "marquee", "object", "template",
];

fn apply_start_tag_rules(
    document: &mut HTMLDocument,
    stack: &mut Vec<OpenElement>,
    root: NodeID,
    name: &str,
) {
    if CLOSES_P.contains(&name) {
        close_in_scope(stack, &["p"], &[DEFAULT_SCOPE, &["button"]]);
    }
    match name {
        "li" => close_in_scope(
            stack,
            &["li"],
            &[DEFAULT_SCOPE, &["ol", "ul", "menu", "dir"]],
        ),
        "dt" | "dd" => close_in_scope(stack, &["dt", "dd"], &[DEFAULT_SCOPE, &["dl"]]),
        "option" | "optgroup" => {
            if current_name(stack) == Some("option") {
                stack.pop();
            }
            if name == "optgroup" && current_name(stack) == Some("optgroup") {
                stack.pop();
            }
        }
        "caption" | "colgroup" | "col" | "tbody" | "thead" | "tfoot" => {
            let targets: &[&str] = if name == "col" {
                &["td", "th", "tr", "tbody", "thead", "tfoot", "caption"]
            } else {
                &[
                    "td", "th", "tr", "tbody", "thead", "tfoot", "caption", "colgroup",
                ]
            };
            close_in_scope(stack, targets, &[&["table", "html", "template"]]);
            if name == "col" && current_name(stack) == Some("table") {
                insert_implied(document, stack, root, "colgroup");
            }
        }
        "tr" => {
            close_in_scope(
                stack,
                &["td", "th", "tr", "caption", "colgroup"],
                &[&["table", "html", "template"]],
            );
            if current_name(stack) == Some("table") {
                insert_implied(document, stack, root, "tbody");
            }
        }
        "td" | "th" => {
            close_in_scope(
                stack,
                &["td", "th", "caption", "colgroup"],
                &[&["table", "tr", "html", "template"]],
            );
            if current_name(stack) == Some("table") {
                insert_implied(document, stack, root, "tbody");
            }
            if matches!(current_name(stack), Some("tbody" | "thead" | "tfoot")) {
                insert_implied(document, stack, root, "tr");
            }
        }
        _ => {}
    }
}

fn close_in_scope(stack: &mut Vec<OpenElement>, targets: &[&str], boundaries: &[&[&str]]) {
    let mut outermost = None;
    for position in (0..stack.len()).rev() {
        let name = &stack[position].name;
        if targets.contains(&name.as_str()) {
            outermost = Some(position);
        } else if boundaries.iter().any(|set| set.contains(&name.as_str())) {
            break;
        }
    }
    if let Some(position) = outermost {
        log::trace!("{} open elements implicitly closed", stack.len() - position);
        stack.truncate(position);
    }
}

fn current_name(stack: &[OpenElement]) -> Option<&str> {
    stack.last().map(|element| element.name.as_str())
}

fn insert_implied(
    document: &mut HTMLDocument,
    stack: &mut Vec<OpenElement>,
    root: NodeID,
    name: &str,
) {
    log::trace!("inserting implied <{name}>");
    let id = document.push_node(NodeKind::Element(ElementData::new(
        name.to_owned(),
        Namespace::Html,
        Vec::new(),
    )));
    document.append_child(current_parent(stack, root), id);
    stack.push(OpenElement {
        id,
        name: name.to_owned(),
        is_svg: false,
    });
}

fn current_parent(stack: &[OpenElement], root: NodeID) -> NodeID {
    stack.last().map_or(root, |element| element.id)
}

fn parse_start_tag(tag: &str) -> (String, Vec<Attribute>) {
    let mut parts = tag.splitn(2, char::is_whitespace);
    let name = parts.next().unwrap_or_default().to_ascii_lowercase();
    let mut attributes = Vec::new();
    let mut rest = parts.next().unwrap_or_default().trim();
    while !rest.is_empty() {
        rest = rest.trim_start();
        let end = rest
            .find(|character: char| character.is_whitespace() || character == '=')
            .unwrap_or(rest.len());
        let attribute_name = rest[..end].to_ascii_lowercase();
        rest = rest[end..].trim_start();
        let mut value = String::new();
        if let Some(after_equals) = rest.strip_prefix('=') {
            rest = after_equals.trim_start();
            if let Some(quote) = rest
                .chars()
                .next()
                .filter(|quote| *quote == '\'' || *quote == '"')
            {
                rest = &rest[quote.len_utf8()..];
                if let Some(end) = rest.find(quote) {
                    value = decode_html_entities(&rest[..end], true);
                    rest = &rest[end + quote.len_utf8()..];
                } else {
                    value = decode_html_entities(rest, true);
                    rest = "";
                }
            } else if let Some(end) = rest.find(char::is_whitespace) {
                value = decode_html_entities(&rest[..end], true);
                rest = &rest[end..];
            } else {
                value = decode_html_entities(rest, true);
                rest = "";
            }
        }
        if !attribute_name.is_empty() {
            attributes.push(Attribute::new(attribute_name, value));
        }
    }
    (name, attributes)
}

fn is_void_element(name: &str) -> bool {
    matches!(
        name,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}
