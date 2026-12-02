use crate::{
    Attribute, Doctype, ElementData, HTMLDocument, Namespace, NodeID, NodeKind,
    escape_characters::decode_html_entities,
};

/// Parses raw HTML into an arena-backed document tree.
pub fn parse_raw_html(raw: String) -> HTMLDocument {
    log::debug!("parsing html document: {} bytes", raw.len());
    let mut document = HTMLDocument::new();
    let root = *document.get_root();
    let mut stack = Vec::<NodeID>::new();
    let mut cursor = 0;

    while let Some(relative_open) = raw[cursor..].find('<') {
        let open = cursor + relative_open;
        append_text(
            &mut document,
            current_parent(&stack, root),
            &raw[cursor..open],
            cursor,
            open,
        );
        // Only `<` followed by a letter, `!`, `/`, or `?` starts markup
        // (HTML §13.2.5.6); anything else, as in `a<3`, is literal text.
        if !raw[open + 1..]
            .chars()
            .next()
            .is_some_and(|next| next.is_ascii_alphabetic() || matches!(next, '!' | '/' | '?'))
        {
            append_text(
                &mut document,
                current_parent(&stack, root),
                "<",
                open,
                open + 1,
            );
            cursor = open + 1;
            continue;
        }
        // A comment runs to the first `-->`, even when its text holds `>`.
        if raw[open..].starts_with("<!--") {
            let body_start = open + 4;
            let (body_end, after) = match raw[body_start..].find("-->") {
                Some(relative) => (body_start + relative, body_start + relative + 3),
                None => (raw.len(), raw.len()),
            };
            let comment = &raw[body_start..body_end];
            log::trace!("comment at byte {open} ({} bytes)", comment.len());
            let id = document.push_node(NodeKind::Comment(comment.to_owned()));
            document.append_child(current_parent(&stack, root), id);
            cursor = after;
            continue;
        }
        let Some(close) = tag_end(&raw, open) else {
            log::debug!("unterminated tag at byte {open}; treating rest as text");
            append_text(
                &mut document,
                current_parent(&stack, root),
                &raw[open..],
                open,
                raw.len(),
            );
            cursor = raw.len();
            break;
        };
        let tag = raw[open + 1..close].trim();
        cursor = close + 1;

        if tag
            .get(..8)
            .is_some_and(|name| name.eq_ignore_ascii_case("!doctype"))
        {
            log::trace!("doctype at byte {open}");
            let id = document.push_node(NodeKind::Doctype(Doctype::new(
                Some(tag[8..].trim().to_ascii_lowercase()),
                None,
                None,
            )));
            document.append_child(root, id);
            continue;
        }
        if let Some(closing) = tag.strip_prefix('/') {
            let name = closing
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            if let Some(position) = stack
                .iter()
                .rposition(|id| element_name(&document, *id) == Some(name.as_str()))
            {
                log::trace!("end tag </{name}> closes element at depth {position}");
                stack.truncate(position);
            } else {
                log::debug!("ignoring unmatched end tag </{name}> at byte {open}");
            }
            continue;
        }
        if tag.starts_with('!') || tag.starts_with('?') {
            log::debug!("ignoring unsupported markup declaration at byte {open}");
            continue;
        }

        let self_closing = tag.ends_with('/');
        let (name, attributes) = parse_start_tag(tag.trim_end_matches('/').trim());
        if name.is_empty() {
            log::debug!("ignoring tag with empty name at byte {open}");
            continue;
        }
        let namespace = match name.as_str() {
            "svg" => Namespace::Svg,
            "math" => Namespace::MathMl,
            _ if stack.iter().any(|id| {
                matches!(
                    document.get_node(*id).map(|node| node.get_kind()),
                    Some(NodeKind::Element(element))
                        if *element.get_namespace() == Namespace::Svg
                )
            }) =>
            {
                Namespace::Svg
            }
            _ => Namespace::Html,
        };
        if namespace == Namespace::Html {
            apply_start_tag_rules(&mut document, &mut stack, root, &name);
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
        document.append_child(current_parent(&stack, root), id);
        if namespace == Namespace::Html
            && let Some(kind) = text_only_kind(&name)
        {
            // The element's contents up to its end tag are text, never
            // markup, so `if (a<b)` in a script stays script source.
            let (text_end, after) = raw_text_end(&raw, cursor, &name);
            let text = &raw[cursor..text_end];
            if !text.is_empty() {
                log::trace!("{kind:?} text of <{name}> at bytes {cursor}..{text_end}");
                let text = match kind {
                    TextOnly::Raw => text.to_owned(),
                    TextOnly::EscapableRaw => decode_html_entities(text, false),
                };
                let text_id = document.push_node(NodeKind::Text(text));
                document.append_child(id, text_id);
            }
            cursor = after;
            continue;
        }
        if !self_closing && !is_void_element(&name) {
            stack.push(id);
        }
    }
    if cursor < raw.len() {
        append_text(
            &mut document,
            current_parent(&stack, root),
            &raw[cursor..],
            cursor,
            raw.len(),
        );
    }
    log::debug!(
        "parsed html document: {} nodes, {} elements left open at eof",
        document.get_nodes_count(),
        stack.len()
    );
    document
}

/// The byte offset of the `>` that ends the tag opened at `open`, skipping
/// any `>` inside a quoted attribute value, or `None` when the tag is
/// unterminated.
fn tag_end(raw: &str, open: usize) -> Option<usize> {
    let bytes = raw.as_bytes();
    let mut index = open + 1;
    while index < bytes.len() {
        match bytes[index] {
            b'>' => return Some(index),
            b'=' => {
                index += 1;
                while bytes.get(index).is_some_and(u8::is_ascii_whitespace) {
                    index += 1;
                }
                if let Some(&quote @ (b'"' | b'\'')) = bytes.get(index) {
                    let value_start = index + 1;
                    let Some(relative) = bytes[value_start..].iter().position(|b| *b == quote)
                    else {
                        // An unclosed quote: fall back to the first `>`.
                        return raw[open..].find('>').map(|relative| open + relative);
                    };
                    index = value_start + relative + 1;
                }
            }
            _ => index += 1,
        }
    }
    None
}

/// How an element whose contents are only text treats character references.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextOnly {
    /// Raw text elements (HTML §13.1.2): contents are taken verbatim.
    Raw,
    /// Escapable raw text elements: character references are decoded.
    EscapableRaw,
}

/// Whether the HTML element `name` holds only text up to its end tag, and of
/// which kind. `noscript` is raw text because the browser runs scripts.
fn text_only_kind(name: &str) -> Option<TextOnly> {
    match name {
        "script" | "style" | "xmp" | "iframe" | "noembed" | "noframes" | "noscript" => {
            Some(TextOnly::Raw)
        }
        "title" | "textarea" => Some(TextOnly::EscapableRaw),
        _ => None,
    }
}

/// Finds the end tag closing the text-only element `name` whose contents
/// start at `start`: an ASCII case-insensitive `</name` followed by
/// whitespace, `/`, or `>`. Returns where the text ends and where parsing
/// resumes after the end tag; without an end tag the text runs to the end
/// of the input.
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

/// Elements that end an open `p` when their start tag appears (HTML
/// §13.2.6.4.7, "in body": "close a p element" for these tags).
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

/// The element types that bound the default "has an element in scope" check
/// (HTML §13.2.4.2), HTML namespace only.
const DEFAULT_SCOPE: &[&str] = &[
    "applet", "caption", "html", "table", "td", "th", "marquee", "object", "template",
];

/// Applies the parts of HTML tree construction (§13.2.6.4.7 "in body",
/// §13.2.6.4.9 "in table", §13.2.6.4.13 "in table body", §13.2.6.4.14 "in
/// row") that a start tag `name` triggers before its element is inserted:
/// it closes elements the tag implicitly ends (`p` before a block, the
/// previous `li`, `dt`/`dd`, `option`, table cell, or row) and opens the
/// `tbody` and `tr` a table row or cell implies. Missing end tags such as
/// `<li>a<li>b` and `<td>a<td>b` therefore build the same tree as in other
/// browsers, and every `tr` sits in a row group.
///
/// Limitation: this is a subset of the algorithm. Foster parenting of
/// content misplaced inside tables, the adoption agency algorithm for
/// misnested formatting elements, and implied `html`/`head`/`body`
/// elements are not implemented.
fn apply_start_tag_rules(
    document: &mut HTMLDocument,
    stack: &mut Vec<NodeID>,
    root: NodeID,
    name: &str,
) {
    if CLOSES_P.contains(&name) {
        close_in_scope(document, stack, &["p"], &[DEFAULT_SCOPE, &["button"]]);
    }
    match name {
        "li" => {
            close_in_scope(
                document,
                stack,
                &["li"],
                &[DEFAULT_SCOPE, &["ol", "ul", "menu", "dir"]],
            );
        }
        "dt" | "dd" => {
            close_in_scope(document, stack, &["dt", "dd"], &[DEFAULT_SCOPE, &["dl"]]);
        }
        "option" | "optgroup" => {
            if current_name(document, stack) == Some("option") {
                stack.pop();
            }
            if name == "optgroup" && current_name(document, stack) == Some("optgroup") {
                stack.pop();
            }
        }
        "caption" | "colgroup" | "col" | "tbody" | "thead" | "tfoot" => {
            // A new row group (or caption/columns) ends the open cell, row,
            // row group, and column group of the current table; a `col`
            // stays inside an open column group.
            let targets: &[&str] = if name == "col" {
                &["td", "th", "tr", "tbody", "thead", "tfoot", "caption"]
            } else {
                &[
                    "td", "th", "tr", "tbody", "thead", "tfoot", "caption", "colgroup",
                ]
            };
            close_in_scope(document, stack, targets, &[&["table", "html", "template"]]);
            if name == "col" && current_name(document, stack) == Some("table") {
                insert_implied(document, stack, root, "colgroup");
            }
        }
        "tr" => {
            close_in_scope(
                document,
                stack,
                &["td", "th", "tr", "caption", "colgroup"],
                &[&["table", "html", "template"]],
            );
            if current_name(document, stack) == Some("table") {
                insert_implied(document, stack, root, "tbody");
            }
        }
        "td" | "th" => {
            close_in_scope(
                document,
                stack,
                &["td", "th", "caption", "colgroup"],
                &[&["table", "tr", "html", "template"]],
            );
            if current_name(document, stack) == Some("table") {
                insert_implied(document, stack, root, "tbody");
            }
            if matches!(
                current_name(document, stack),
                Some("tbody" | "thead" | "tfoot")
            ) {
                insert_implied(document, stack, root, "tr");
            }
        }
        _ => {}
    }
}

/// Pops the stack of open elements up to and including the outermost
/// element named one of `targets` that is in scope: no element named in
/// any of `boundaries` sits between it and the current node. A new row, for
/// example, closes both the open cell and the row holding it. Does nothing
/// when no such element is in scope.
fn close_in_scope(
    document: &HTMLDocument,
    stack: &mut Vec<NodeID>,
    targets: &[&str],
    boundaries: &[&[&str]],
) {
    let mut outermost = None;
    for position in (0..stack.len()).rev() {
        let Some(name) = element_name(document, stack[position]) else {
            continue;
        };
        if targets.contains(&name) {
            outermost = Some(position);
        } else if boundaries.iter().any(|set| set.contains(&name)) {
            break;
        }
    }
    if let Some(position) = outermost {
        log::trace!("{} open elements implicitly closed", stack.len() - position);
        stack.truncate(position);
    }
}

/// The name of the current node (the innermost open element), if any.
fn current_name<'a>(document: &'a HTMLDocument, stack: &[NodeID]) -> Option<&'a str> {
    stack.last().and_then(|id| element_name(document, *id))
}

/// Inserts an element `name` with no attributes that the markup implies,
/// such as the `tbody` around a table's rows, and makes it the current node.
fn insert_implied(document: &mut HTMLDocument, stack: &mut Vec<NodeID>, root: NodeID, name: &str) {
    log::trace!("inserting implied <{name}>");
    let id = document.push_node(NodeKind::Element(ElementData::new(
        name.to_owned(),
        Namespace::Html,
        Vec::new(),
    )));
    document.append_child(current_parent(stack, root), id);
    stack.push(id);
}

fn current_parent(stack: &[NodeID], root: NodeID) -> NodeID {
    stack.last().copied().unwrap_or(root)
}

fn append_text(document: &mut HTMLDocument, parent: NodeID, text: &str, start: usize, end: usize) {
    if text.is_empty() {
        return;
    }
    log::trace!("text node at bytes {start}..{end}");
    // Decode after tokenizing markup so a decoded `<` remains text and
    // cannot introduce new elements into the tree.
    let text = decode_html_entities(text, false);
    // Text that follows a text node, such as the rest of `a<3 b` after the
    // literal `<`, extends that node rather than starting another one.
    let last_child = document
        .get_node(parent)
        .and_then(|node| node.get_children().last().copied());
    if let Some(NodeKind::Text(existing)) = last_child
        .and_then(|child| document.get_mut_node(child))
        .map(|node| node.get_mut_kind())
    {
        existing.push_str(&text);
        return;
    }
    let id = document.push_node(NodeKind::Text(text));
    document.append_child(parent, id);
}

fn element_name(document: &HTMLDocument, id: NodeID) -> Option<&str> {
    match document.get_node(id)?.get_kind() {
        NodeKind::Element(element) => Some(element.get_name()),
        _ => None,
    }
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
