use crate::{
    Attribute, Doctype, ElementData, HTMLDocument, Namespace, NodeID, NodeKind,
    escape_characters::decode_html_entities,
};

/// Parses raw HTML into an arena-backed document tree.
pub fn parse_raw_html(raw: String) -> HTMLDocument {
    log::debug!("parsing html document: {} bytes", raw.len());
    let mut document = HTMLDocument::new();
    let root = *document.get_root();
    let mut stack = Vec::<NodeID>::new(); // Keeps track of open elements. elements that have not been closed with '</___>' yet.
    let mut cursor = 0; // Current byte.

    // Loops for every found open '<' position.
    while let Some(relative_open) = find_next_open(&raw, cursor) {
        let open = cursor + relative_open;
        let parent = current_parent(&stack, root);

        // Appends text prior to open to parent node
        append_text(&mut document, parent, &raw[cursor..open], cursor, open);

        // Finds next close '>', else append rest of text to parent.
        let Some(relative_close) = find_tag_close(&raw, open) else {
            log::debug!("unterminated tag at byte {open}; treating rest as text");
            append_text(&mut document, parent, &raw[open..], open, raw.len());
            cursor = raw.len();
            break;
        };
        let close = open + relative_close;

        // Every character between open and close.
        let tag = raw[open + 1..close].trim();
        cursor = close + 1;

        // A '<' followed by whitespace is not the start of a tag. Preserve
        // this malformed markup as text instead of dropping it as an element.
        if is_whitespace_after_open(&raw[open + 1..close]) {
            log::debug!("`<` followed by whitespace at byte {open}; treating as text");
            append_text(&mut document, parent, &raw[open..cursor], open, cursor);
            continue;
        }
        // Parse ordinary elements before checking the less-common special tokens.
        if append_start_element(&mut document, &mut stack, parent, tag, open) {
            continue;
        }
        // Attempts to close current element on stack.
        if close_element(&document, &mut stack, tag, open) {
            continue;
        }
        // Attempts to parse comment.
        if append_comment(&mut document, parent, tag, open) {
            continue;
        }
        // Attempts to parse doctype.
        if append_doctype(&mut document, root, tag, open) {
            continue;
        }
        // // Continues if unsupported. (Currently serves no function)
        // if is_unsupported_markup(tag) {
        //     log::debug!("ignoring unsupported markup declaration at byte {open}");
        //     continue;
        // }
    }
    // Appends remaining text to root.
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
fn current_parent(stack: &[NodeID], root: NodeID) -> NodeID {
    stack.last().copied().unwrap_or(root)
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
        NodeKind::Text(decode_html_entities(text, false)),
    );
    document.append_child(parent, id);
}

/// Parses and appends an ordinary start-tag element when the token is one.
fn append_start_element(
    document: &mut HTMLDocument,
    stack: &mut Vec<NodeID>,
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
    let namespace = element_namespace(document, stack, &name);
    log::trace!(
        "start tag <{name}> at byte {open} ({} attributes, self_closing={self_closing})",
        attributes.len()
    );
    append_element(
        document,
        stack,
        parent,
        name,
        namespace,
        attributes,
        self_closing,
    );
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
fn close_element(document: &HTMLDocument, stack: &mut Vec<NodeID>, tag: &str, open: usize) -> bool {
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
        .rposition(|id| element_name(document, *id) == Some(name.as_str()))
    {
        log::trace!("end tag </{name}> closes element at depth {position}");
        stack.truncate(position);
    } else {
        log::debug!("ignoring unmatched end tag </{name}> at byte {open}");
    }
    true
}

// /// Checks whether a token is an unsupported declaration or processing instruction.
// fn is_unsupported_markup(tag: &str) -> bool {
//     tag.starts_with('!') || tag.starts_with('?')
// }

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

/// Determines the namespace for a newly parsed element.
fn element_namespace(document: &HTMLDocument, stack: &[NodeID], name: &str) -> Namespace {
    match name {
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
    }
}

/// Creates, attaches, and optionally opens an element node.
fn append_element(
    document: &mut HTMLDocument,
    stack: &mut Vec<NodeID>,
    parent: NodeID,
    name: String,
    namespace: Namespace,
    attributes: Vec<Attribute>,
    self_closing: bool,
) {
    let id = document.push_node(NodeKind::Element(ElementData::new(
        name.clone(),
        namespace,
        attributes,
    )));
    document.append_child(parent, id);
    if !self_closing && !is_void_element(&name) {
        stack.push(id);
    }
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
