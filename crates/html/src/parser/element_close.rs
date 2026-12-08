use super::shared::OpenElement;

pub(super) fn can_parse(cursor: usize, open: usize, tag: Option<&str>) -> bool {
    cursor == open && tag.is_some_and(|tag| tag.starts_with('/'))
}

pub(super) fn parse(stack: &mut Vec<OpenElement>, tag: &str, open: usize) {
    let name = tag[1..]
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if let Some(position) = stack.iter().rposition(|element| element.name == name) {
        log::trace!("end tag </{name}> closes element at depth {position}");
        stack.truncate(position);
    } else {
        log::debug!("ignoring unmatched end tag </{name}> at byte {open}");
    }
}
