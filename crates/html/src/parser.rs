use crate::{
    Attribute, Doctype, ElementData, HTMLDocument, Namespace, NodeID, NodeKind,
    escape_characters::decode_html_entities,
};

struct OpenElement {
    id: NodeID,
    is_svg: bool,
}

/// Parses raw HTML into an arena-backed document tree.
pub fn parse_raw_html(raw: String) -> HTMLDocument {
    log::debug!("parsing html document: {} bytes", raw.len());
    let mut document = HTMLDocument::new();
    let root = *document.get_root();
    let mut stack = Vec::<OpenElement>::new();
    let mut svg_depth = 0;
    let mut cursor = 0;

    while let Some(relative_open) = find_next_open(&raw, cursor) {
        let open = cursor + relative_open;
        let parent = current_parent(&stack, root);

        append_text(&mut document, parent, &raw[cursor..open], cursor, open);

        let Some(relative_close) = find_tag_close(&raw, open) else {
            log::debug!("unterminated tag at byte {open}; treating rest as text");
            append_text(&mut document, parent, &raw[open..], open, raw.len());
            cursor = raw.len();
            break;
        };
        let close = open + relative_close;

        let tag = raw[open + 1..close].trim();
        cursor = close + 1;

        if is_whitespace_after_open(&raw[open + 1..close]) {
            log::debug!("`<` followed by whitespace at byte {open}; treating as text");
            append_text(&mut document, parent, &raw[open..cursor], open, cursor);
            continue;
        }
        if append_start_element(&mut document, &mut stack, &mut svg_depth, parent, tag, open) {
            continue;
        }
        if close_element(&document, &mut stack, &mut svg_depth, tag, open) {
            continue;
        }
        if append_comment(&mut document, parent, tag, open) {
            continue;
        }
        if append_doctype(&mut document, root, tag, open) {
            continue;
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

/// Finds the next opening-markup delimiter after the cursor.
fn find_next_open(raw: &str, cursor: usize) -> Option<usize> {
    raw[cursor..].find('<')
}

/// Finds the closing delimiter for a markup token.
fn find_tag_close(raw: &str, open: usize) -> Option<usize> {
    raw[open..].find('>')
}

/// Returns the currently open element or the document root.
fn current_parent(stack: &[OpenElement], root: NodeID) -> NodeID {
    stack.last().map_or(root, |element| element.id)
}

/// Decodes and appends a non-empty text segment to its parent.
fn append_text(document: &mut HTMLDocument, parent: NodeID, text: &str, start: usize, end: usize) {
    if text.is_empty() {
        return;
    }
    log::trace!("text node at bytes {start}..{end}");
    let id = document.push_node(
        // Decode after tokenizing markup so a decoded `<` remains text and
        // cannot introduce new elements into the tree.
        NodeKind::Text(decode_entities_if_needed(text, false)),
    );
    document.append_child(parent, id);
}

/// Decodes entities only when the source contains an entity marker.
fn decode_entities_if_needed(value: &str, in_attribute: bool) -> String {
    if value.as_bytes().contains(&b'&') {
        decode_html_entities(value, in_attribute)
    } else {
        value.to_owned()
    }
}

/// Parses and appends an ordinary start-tag element when the token is one.
fn append_start_element(
    document: &mut HTMLDocument,
    stack: &mut Vec<OpenElement>,
    svg_depth: &mut usize,
    parent: NodeID,
    tag: &str,
    open: usize,
) -> bool {
    if tag.starts_with('/') || tag.starts_with('!') || tag.starts_with('?') {
        return false;
    }

    let self_closing = tag.ends_with('/');
    let (name, attributes) = parse_start_tag(tag.trim_end_matches('/').trim());
    if name.is_empty() {
        log::debug!("ignoring tag with empty name at byte {open}");
        return true;
    }
    let namespace = element_namespace(*svg_depth, &name);
    log::trace!(
        "start tag <{name}> at byte {open} ({} attributes, self_closing={self_closing})",
        attributes.len()
    );
    if append_element(
        document,
        stack,
        parent,
        name,
        namespace,
        attributes,
        self_closing,
    ) {
        *svg_depth += 1;
    }
    true
}

/// Checks whether an opening delimiter is followed by whitespace.
fn is_whitespace_after_open(markup: &str) -> bool {
    markup.chars().next().is_some_and(char::is_whitespace)
}

/// Appends a comment token and reports whether the token was a comment.
fn append_comment(document: &mut HTMLDocument, parent: NodeID, tag: &str, open: usize) -> bool {
    let Some(comment_body) = tag.strip_prefix("!--") else {
        return false;
    };
    let comment = comment_body.strip_suffix("--").unwrap_or(comment_body);
    log::trace!("comment at byte {open} ({} bytes)", comment.len());
    let id = document.push_node(NodeKind::Comment(comment.to_owned()));
    document.append_child(parent, id);
    true
}

/// Appends a doctype token and reports whether the token was a doctype.
fn append_doctype(document: &mut HTMLDocument, root: NodeID, tag: &str, open: usize) -> bool {
    if !tag
        .get(..8)
        .is_some_and(|name| name.eq_ignore_ascii_case("!doctype"))
    {
        return false;
    }
    log::trace!("doctype at byte {open}");
    let id = document.push_node(NodeKind::Doctype(Doctype::new(
        Some(tag[8..].trim().to_ascii_lowercase()),
        None,
        None,
    )));
    document.append_child(root, id);
    true
}

/// Closes the matching open element and reports whether the token was closing markup.
fn close_element(
    document: &HTMLDocument,
    stack: &mut Vec<OpenElement>,
    svg_depth: &mut usize,
    tag: &str,
    open: usize,
) -> bool {
    let Some(closing) = tag.strip_prefix('/') else {
        return false;
    };
    let name = closing
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if let Some(position) = stack
        .iter()
        .rposition(|element| element_name(document, element.id) == Some(name.as_str()))
    {
        log::trace!("end tag </{name}> closes element at depth {position}");
        *svg_depth -= stack[position..]
            .iter()
            .filter(|element| element.is_svg)
            .count();
        stack.truncate(position);
    } else {
        log::debug!("ignoring unmatched end tag </{name}> at byte {open}");
    }
    true
}

/// Parses an opening tag into its normalized name and attributes.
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
                    value = decode_entities_if_needed(&rest[..end], true);
                    rest = &rest[end + quote.len_utf8()..];
                } else {
                    value = decode_entities_if_needed(rest, true);
                    rest = "";
                }
            } else if let Some(end) = rest.find(char::is_whitespace) {
                value = decode_entities_if_needed(&rest[..end], true);
                rest = &rest[end..];
            } else {
                value = decode_entities_if_needed(rest, true);
                rest = "";
            }
        }
        if !attribute_name.is_empty() {
            attributes.push(Attribute::new(attribute_name, value));
        }
    }
    (name, attributes)
}

/// Determines the namespace for a newly parsed element.
fn element_namespace(svg_depth: usize, name: &str) -> Namespace {
    match name {
        "svg" => Namespace::Svg,
        "math" => Namespace::MathMl,
        _ if svg_depth > 0 => Namespace::Svg,
        _ => Namespace::Html,
    }
}

/// Creates, attaches, and optionally opens an element node.
fn append_element(
    document: &mut HTMLDocument,
    stack: &mut Vec<OpenElement>,
    parent: NodeID,
    name: String,
    namespace: Namespace,
    attributes: Vec<Attribute>,
    self_closing: bool,
) -> bool {
    let id = document.push_node(NodeKind::Element(ElementData::new(
        name.clone(),
        namespace,
        attributes,
    )));
    document.append_child(parent, id);
    if !self_closing && !is_void_element(&name) {
        let is_svg = namespace == Namespace::Svg;
        stack.push(OpenElement { id, is_svg });
        return is_svg;
    }
    false
}

/// Returns the element name for a node ID when the node is an element.
fn element_name(document: &HTMLDocument, id: NodeID) -> Option<&str> {
    match document.get_node(id)?.get_kind() {
        NodeKind::Element(element) => Some(element.get_name()),
        _ => None,
    }
}

/// Checks whether an element cannot have child nodes.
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
