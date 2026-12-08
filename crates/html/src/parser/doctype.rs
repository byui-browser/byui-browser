use crate::{Doctype, HTMLDocument, NodeID, NodeKind};

pub(super) fn can_parse(cursor: usize, open: usize, tag: Option<&str>) -> bool {
    cursor == open
        && tag.is_some_and(|tag| {
            tag.get(..8)
                .is_some_and(|name| name.eq_ignore_ascii_case("!doctype"))
        })
}

pub(super) fn parse(document: &mut HTMLDocument, root: NodeID, tag: &str, open: usize) {
    log::trace!("doctype at byte {open}");
    let id = document.push_node(NodeKind::Doctype(Doctype::new(
        Some(tag[8..].trim().to_ascii_lowercase()),
        None,
        None,
    )));
    document.append_child(root, id);
}
