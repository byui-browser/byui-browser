use crate::{HTMLDocument, NodeID, NodeKind};

use super::{
    escape_characters::decode_html_entities,
    shared::{OpenElement, current_parent},
};

pub(super) fn can_parse(raw: &str, cursor: usize, open: usize, close: Option<usize>) -> bool {
    cursor < open
        || close.is_none()
        || !raw[open + 1..]
            .chars()
            .next()
            .is_some_and(|next| next.is_ascii_alphabetic() || matches!(next, '!' | '/' | '?'))
}

pub(super) fn parse(
    document: &mut HTMLDocument,
    stack: &[OpenElement],
    root: NodeID,
    raw: &str,
    cursor: usize,
    open: usize,
    close: Option<usize>,
) -> usize {
    let end = if cursor < open {
        open
    } else if close.is_none() {
        raw.len()
    } else {
        open + 1
    };
    append(
        document,
        current_parent(stack, root),
        &raw[cursor..end],
        cursor,
        end,
    );
    end
}

fn append(document: &mut HTMLDocument, parent: NodeID, text: &str, start: usize, end: usize) {
    if text.is_empty() {
        return;
    }
    log::trace!("text node at bytes {start}..{end}");
    let text = decode_html_entities(text, false);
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
