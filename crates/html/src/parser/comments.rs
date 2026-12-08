use crate::{HTMLDocument, NodeID, NodeKind};

use super::shared::{OpenElement, current_parent};

pub(super) fn can_parse(raw: &str, cursor: usize, open: usize) -> bool {
    cursor == open && raw[open..].starts_with("<!--")
}

pub(super) fn parse(
    document: &mut HTMLDocument,
    stack: &[OpenElement],
    root: NodeID,
    raw: &str,
    open: usize,
) -> usize {
    let body_start = open + 4;
    let (body_end, after) = match raw[body_start..].find("-->") {
        Some(relative) => (body_start + relative, body_start + relative + 3),
        None => (raw.len(), raw.len()),
    };
    let comment = &raw[body_start..body_end];
    log::trace!("comment at byte {open} ({} bytes)", comment.len());
    let id = document.push_node(NodeKind::Comment(comment.to_owned()));
    document.append_child(current_parent(stack, root), id);
    after
}
