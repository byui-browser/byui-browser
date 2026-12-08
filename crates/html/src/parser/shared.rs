use crate::NodeID;

pub(super) struct OpenElement {
    pub(super) id: NodeID,
    pub(super) name: String,
    pub(super) is_svg: bool,
}

pub(super) fn current_parent(stack: &[OpenElement], root: NodeID) -> NodeID {
    stack.last().map_or(root, |element| element.id)
}

pub(super) fn tag_end(raw: &str, open: usize) -> Option<usize> {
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
