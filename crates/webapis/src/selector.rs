//! Selector parsing and matching for script APIs such as
//! `querySelectorAll()`, `matches()`, and `closest()`.
//!
//! Parsing and matching reuse the CSS engine (`css::parse_selector_list` and
//! [`css::SelectorMatcher`]), so scripts get the same selector support as
//! stylesheets: type, universal, ID, class, and attribute selectors; the
//! descendant, child, and sibling combinators; and the structural and logical
//! pseudo-classes the style engine implements. `:focus` follows the
//! document's focused element; hover and active state are never set.
//! Pseudo-elements never match, and `:scope` behaves like `:root` rather than
//! the element a query starts from.

use html::{HTMLDocument, NodeID};

/// Error returned when a selector is invalid or unsupported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectorError {
    /// Human-readable explanation of the selector error.
    pub message: String,
}

impl SelectorError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for SelectorError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for SelectorError {}

/// Parses a comma-separated selector list, rejecting empty input.
pub(crate) fn parse_selector_list(selector: &str) -> Result<css::SelectorList, SelectorError> {
    if selector.trim().is_empty() {
        return Err(SelectorError::new("empty selector"));
    }
    let list = css::parse_selector_list(selector).map_err(|error| {
        SelectorError::new(format!("'{selector}' is not a valid selector: {error}"))
    })?;
    if list.selectors.is_empty() {
        return Err(SelectorError::new("empty selector"));
    }
    Ok(list)
}

/// Selector state for a script query: only focus is tracked by the DOM.
fn state(focused: Option<NodeID>) -> css::SelectorState {
    css::SelectorState {
        focused,
        ..css::SelectorState::default()
    }
}

/// The element descendants of `root` matching `selector`, in tree order.
pub(crate) fn query_all(
    document: &HTMLDocument,
    root: NodeID,
    selector: &str,
    focused: Option<NodeID>,
) -> Result<Vec<NodeID>, SelectorError> {
    let list = parse_selector_list(selector)?;
    Ok(css::SelectorMatcher::new(document, state(focused)).query_all(&list, root))
}

/// A reusable matcher bound to one document snapshot and parsed selector.
pub(crate) struct CompiledSelector<'d> {
    matcher: css::SelectorMatcher<'d>,
    list: css::SelectorList,
}

impl<'d> CompiledSelector<'d> {
    /// Parses `selector` and prepares to match it against `document`.
    pub(crate) fn new(
        document: &'d HTMLDocument,
        selector: &str,
        focused: Option<NodeID>,
    ) -> Result<Self, SelectorError> {
        Ok(Self {
            list: parse_selector_list(selector)?,
            matcher: css::SelectorMatcher::new(document, state(focused)),
        })
    }

    /// Whether element `node` matches the selector.
    pub(crate) fn matches(&self, node: NodeID) -> bool {
        self.matcher.matches(&self.list, node)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combinators_and_attribute_selectors_match() {
        let document = html::parse_raw_html(
            "<div id='d'><span class='s'>a</span></div><form name='f'>\
             <input type='hidden' name='a'><input name='q'></form>",
        );
        let root = *document.get_root();
        assert_eq!(
            query_all(&document, root, "#d span", None).unwrap().len(),
            1
        );
        assert_eq!(
            query_all(&document, root, "div > span.s", None)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            query_all(&document, root, "input[type=hidden]", None)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            query_all(&document, root, "form[name=\"f\"] input", None)
                .unwrap()
                .len(),
            2
        );
        assert!(query_all(&document, root, "", None).is_err());
        assert!(query_all(&document, root, "p >", None).is_err());
    }
}
