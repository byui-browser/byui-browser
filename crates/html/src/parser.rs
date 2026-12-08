mod comments;
mod doctype;
mod element;
mod element_close;
mod escape_characters;
mod html5_entities;
mod shared;
mod text;

use crate::HTMLDocument;
use shared::OpenElement;

/// Parses raw HTML into an arena-backed document tree.
pub fn parse_raw_html(raw: impl AsRef<str>) -> HTMLDocument {
    let raw = raw.as_ref();
    log::debug!("parsing html document: {} bytes", raw.len());
    let mut document = HTMLDocument::new();
    let root = *document.get_root();
    let mut stack = Vec::<OpenElement>::new();
    let mut cursor = 0;

    while let Some(relative_open) = raw[cursor..].find('<') {
        let open = cursor + relative_open;
        let close = shared::tag_end(raw, open);
        let tag = close.map(|close| raw[open + 1..close].trim());

        if element_close::can_parse(cursor, open, tag) {
            element_close::parse(&mut stack, tag.expect("validated closing element"), open);
            cursor = close.expect("closing element has a delimiter") + 1;
        } else if element::can_parse(raw, cursor, open, tag) {
            cursor = element::parse(
                raw,
                open,
                close.expect("validated element"),
                &mut document,
                &mut stack,
                root,
            );
        } else if text::can_parse(raw, cursor, open, close) {
            cursor = text::parse(&mut document, &stack, root, raw, cursor, open, close);
        } else if comments::can_parse(raw, cursor, open) {
            cursor = comments::parse(&mut document, &stack, root, raw, open);
        } else if doctype::can_parse(cursor, open, tag) {
            doctype::parse(&mut document, root, tag.expect("validated doctype"), open);
            cursor = close.expect("doctype has a delimiter") + 1;
        } else if let Some(close) = close {
            log::debug!("ignoring unsupported markup declaration at byte {open}");
            cursor = close + 1;
        } else {
            log::debug!("unterminated tag at byte {open}; treating rest as text");
            cursor = text::parse(&mut document, &stack, root, raw, cursor, open, None);
        }
    }

    if cursor < raw.len() {
        text::parse(&mut document, &stack, root, raw, cursor, raw.len(), None);
    }
    log::debug!(
        "parsed html document: {} nodes, {} elements left open at eof",
        document.get_nodes_count(),
        stack.len()
    );
    document
}
