//! Browser-owned state that form controls and form submission share with
//! [`Document`]: the document's character encoding, the browser's
//! new-browsing-context navigation hook, textarea values, and the direction
//! of text-control selections.
//!
//! Input values and selections already live in [`Document`]'s maps; this
//! module adds the text-control view over them that user editing needs
//! (byte-offset selections with a direction, and `<textarea>` values).

use std::collections::{HashMap, HashSet};
use std::fmt;

use html::{NodeID, NodeKind};
use js::JsResult;

use super::{Document, InputSelectionState, InputValueState};
use crate::location::LocationNavigate;

/// Per-document state used by form controls and form submission.
#[derive(Clone, Default)]
pub(crate) struct BrowsingState {
    /// The encoding the document was decoded with; `None` means UTF-8.
    encoding: Option<&'static encoding_rs::Encoding>,
    /// The browser's navigation callback used for new top-level browsing
    /// contexts (tabs), which must not run this document's `beforeunload`.
    navigate: Option<LocationNavigate>,
    /// Text controls whose selection was extended backwards (the focus end
    /// is the selection start).
    backward_selections: HashSet<NodeID>,
    /// The value each text control had when it last gained focus, used to
    /// fire `change` when focus leaves after a user edit.
    focus_values: HashMap<NodeID, String>,
    /// The browser cookie jar behind `document.cookie`; see
    /// [`crate::CookieStore`].
    pub(crate) cookie_store: Option<std::sync::Arc<dyn crate::CookieStore>>,
}

impl fmt::Debug for BrowsingState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BrowsingState")
            .field("encoding", &self.encoding.map(encoding_rs::Encoding::name))
            .field("navigate", &self.navigate.is_some())
            .field("backward_selections", &self.backward_selections)
            .field("focus_values", &self.focus_values)
            .field("cookie_store", &self.cookie_store.is_some())
            .finish()
    }
}

/// The kind of text a form control lets the user edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextControlKind {
    /// A single-line `<input>`; `password` hides its characters.
    SingleLine { password: bool },
    /// A multi-line `<textarea>`.
    MultiLine,
}

impl Document {
    /// Connects `document.cookie` to the browser's cookie jar through
    /// `store`. Call this before exposing the document to scripts; clones of
    /// the document share the store.
    pub fn set_cookie_store(&mut self, store: std::sync::Arc<dyn crate::CookieStore>) {
        self.browsing.cookie_store = Some(store);
    }

    /// The store installed by [`Self::set_cookie_store`], if any.
    pub(crate) fn cookie_store(&self) -> Option<std::sync::Arc<dyn crate::CookieStore>> {
        self.browsing.cookie_store.clone()
    }

    /// Records the character encoding the document was decoded with.
    ///
    /// `label` is a WHATWG Encoding Standard label such as `"utf-8"`,
    /// `"iso-8859-1"`, or `"windows-1252"`. Unknown labels are ignored and
    /// leave the previous encoding (UTF-8 by default). Form submission uses
    /// this encoding for `application/x-www-form-urlencoded` data unless the
    /// form's `accept-charset` names another supported encoding.
    pub fn set_character_encoding(&mut self, label: &str) {
        match encoding_rs::Encoding::for_label(label.trim().as_bytes()) {
            Some(encoding) => self.browsing.encoding = Some(encoding),
            None => log::debug!("ignoring unknown document encoding label {label:?}"),
        }
    }

    /// The WHATWG name of the document's character encoding, such as
    /// `"UTF-8"` or `"windows-1252"`.
    pub fn character_encoding(&self) -> &'static str {
        self.encoding().name()
    }

    pub(crate) fn encoding(&self) -> &'static encoding_rs::Encoding {
        self.browsing.encoding.unwrap_or(encoding_rs::UTF_8)
    }

    /// Lets hyperlinks and forms open new top-level browsing contexts.
    ///
    /// `navigate` is the browser's raw page-navigation callback. It receives
    /// [`NavigationBehavior::NewTab`](crate::NavigationBehavior::NewTab)
    /// requests for `target="_blank"` and modifier clicks. Without it those
    /// requests are ignored, which matches a browser that only has the
    /// current browsing context.
    pub fn set_new_context_navigation(&mut self, navigate: LocationNavigate) {
        self.browsing.navigate = Some(navigate);
    }

    pub(crate) fn new_context_navigation(&self) -> Option<LocationNavigate> {
        self.browsing.navigate.clone()
    }

    /// Returns the editable text kind of `node`, or `None` when it is not a
    /// text control (text-like `<input>` or `<textarea>`).
    pub(crate) fn text_control_kind(&self, node: NodeID) -> Option<TextControlKind> {
        let source = self.html_document()?;
        let NodeKind::Element(element) = source.get_node(node)?.get_kind() else {
            return None;
        };
        if *element.get_namespace() != html::Namespace::Html {
            return None;
        }
        match element.get_name().as_str() {
            "textarea" => Some(TextControlKind::MultiLine),
            "input" => {
                let input_type = element
                    .get_attribute("type".into())
                    .map(|attribute| attribute.get_value().to_ascii_lowercase())
                    .unwrap_or_default();
                is_text_input_type(&input_type).then_some(TextControlKind::SingleLine {
                    password: input_type == "password",
                })
            }
            _ => None,
        }
    }

    /// Returns a `<textarea>`'s current value: the user- or script-set
    /// value when dirty, otherwise its child text (the default value).
    pub(crate) fn textarea_value(&self, node: NodeID) -> Option<String> {
        if let Some(state) = self.input_values.get(&node).filter(|state| state.dirty) {
            return Some(state.value.clone());
        }
        let source = self.html_document()?;
        let NodeKind::Element(element) = source.get_node(node)?.get_kind() else {
            return None;
        };
        if element.get_name() != "textarea" {
            return None;
        }
        let mut text = String::new();
        for child in source.get_node(node)?.get_children() {
            if let Some(NodeKind::Text(data)) =
                source.get_node(*child).map(|child| child.get_kind())
            {
                text.push_str(data);
            }
        }
        // The parser drops one leading newline; normalize line breaks as the
        // textarea API value does.
        Some(text.replace("\r\n", "\n").replace('\r', "\n"))
    }

    /// Sets a `<textarea>`'s value and marks it dirty, as the `value`
    /// setter does. The caret moves to the end of the new value.
    pub(crate) fn set_textarea_value(&mut self, node: NodeID, value: String) {
        let value = value.replace("\r\n", "\n").replace('\r', "\n");
        let end = value.encode_utf16().count();
        self.input_values
            .insert(node, InputValueState { value, dirty: true });
        self.input_selections
            .insert(node, InputSelectionState { start: end, end });
        self.browsing.backward_selections.remove(&node);
    }

    /// Returns a text control's current value.
    pub(crate) fn text_control_value(&mut self, node: NodeID) -> Option<String> {
        match self.text_control_kind(node)? {
            TextControlKind::MultiLine => self.textarea_value(node),
            TextControlKind::SingleLine { .. } => self.input_value(node),
        }
    }

    /// Returns a text control's selection as byte offsets into its value
    /// (start ≤ end) and whether the selection's focus is at its start.
    ///
    /// A control that has never been edited has its caret at the end of its
    /// value when it is first focused by the user; see
    /// [`Self::place_caret_at_end`].
    pub(crate) fn text_control_selection(&mut self, node: NodeID) -> Option<(usize, usize, bool)> {
        let value = self.text_control_value(node)?;
        let (start, end) = self
            .input_selections
            .get(&node)
            .map_or((0, 0), |selection| (selection.start, selection.end));
        let start = byte_offset(&value, start);
        let end = byte_offset(&value, end).max(start);
        Some((
            start,
            end,
            self.browsing.backward_selections.contains(&node),
        ))
    }

    /// Places the caret after the last character unless a selection was
    /// already recorded for the control.
    pub(crate) fn place_caret_at_end(&mut self, node: NodeID) {
        if self.input_selections.contains_key(&node) {
            return;
        }
        if let Some(value) = self.text_control_value(node) {
            let end = value.encode_utf16().count();
            self.input_selections
                .insert(node, InputSelectionState { start: end, end });
        }
    }

    /// Stores a user edit: the new `value` and a selection given as byte
    /// offsets into it. The control becomes dirty.
    pub(crate) fn set_text_control_state(
        &mut self,
        node: NodeID,
        value: String,
        (start, end): (usize, usize),
        backward: bool,
    ) {
        let start16 = utf16_offset(&value, start);
        let end16 = utf16_offset(&value, end.max(start));
        self.input_values
            .insert(node, InputValueState { value, dirty: true });
        self.set_text_control_selection16(node, start16, end16, backward);
    }

    /// Moves a text control's selection without changing its value. Offsets
    /// are bytes into the current value.
    pub(crate) fn set_text_control_selection(
        &mut self,
        node: NodeID,
        (start, end): (usize, usize),
        backward: bool,
    ) {
        let Some(value) = self.text_control_value(node) else {
            return;
        };
        let start16 = utf16_offset(&value, start);
        let end16 = utf16_offset(&value, end.max(start));
        self.set_text_control_selection16(node, start16, end16, backward);
    }

    fn set_text_control_selection16(
        &mut self,
        node: NodeID,
        start: usize,
        end: usize,
        backward: bool,
    ) {
        self.input_selections
            .insert(node, InputSelectionState { start, end });
        if backward && start != end {
            self.browsing.backward_selections.insert(node);
        } else {
            self.browsing.backward_selections.remove(&node);
        }
    }

    /// A text control's selection as the DOM reports it: UTF-16 offsets
    /// (start ≤ end, clamped to the value) and whether it is backward.
    pub(crate) fn text_control_selection16(
        &mut self,
        node: NodeID,
    ) -> Option<(usize, usize, bool)> {
        let length = self.text_control_value(node)?.encode_utf16().count();
        let (start, end) = self
            .input_selections
            .get(&node)
            .map_or((0, 0), |selection| (selection.start, selection.end));
        let start = start.min(length);
        Some((
            start,
            end.min(length).max(start),
            self.browsing.backward_selections.contains(&node),
        ))
    }

    /// `setSelectionRange()` for a text control: UTF-16 offsets clamped to
    /// the value's length, with an end before the start moved to the start,
    /// as the HTML Standard requires.
    pub(crate) fn set_text_control_selection_range16(
        &mut self,
        node: NodeID,
        start: usize,
        end: usize,
        backward: bool,
    ) {
        let Some(value) = self.text_control_value(node) else {
            return;
        };
        let length = value.encode_utf16().count();
        let end = end.min(length);
        let start = start.min(end);
        self.set_text_control_selection16(node, start, end, backward);
    }

    /// Remembers `value` as the value a text control had when it gained
    /// focus.
    pub(crate) fn remember_focus_value(&mut self, node: NodeID, value: String) {
        self.browsing.focus_values.insert(node, value);
    }

    /// Forgets and returns the value a control had when it gained focus.
    pub(crate) fn take_focus_value(&mut self, node: NodeID) -> Option<String> {
        self.browsing.focus_values.remove(&node)
    }

    /// Returns every text control value that differs from what the parsed
    /// markup shows, as `(node, value)` pairs in node order.
    ///
    /// Use this to render values typed by the user or set by scripts.
    pub fn control_values(&self) -> Vec<(NodeID, String)> {
        let mut values: Vec<_> = self
            .input_values
            .iter()
            .filter(|(node, state)| state.dirty && self.text_control_kind(**node).is_some())
            .map(|(node, state)| (*node, state.value.clone()))
            .collect();
        values.sort_by_key(|(node, _)| node.get());
        values
    }
}

/// Whether an `<input type>` keyword (lowercase; empty for a missing
/// attribute) is a single-line text control the user can type into.
fn is_text_input_type(input_type: &str) -> bool {
    // Unknown types fall back to the Text state.
    !matches!(
        input_type,
        "hidden"
            | "button"
            | "checkbox"
            | "color"
            | "date"
            | "datetime-local"
            | "file"
            | "image"
            | "month"
            | "radio"
            | "range"
            | "reset"
            | "submit"
            | "time"
            | "week"
    )
}

/// Converts a UTF-16 code unit offset into a byte offset in `value`,
/// clamped to a character boundary.
fn byte_offset(value: &str, utf16: usize) -> usize {
    let mut units = 0;
    for (index, character) in value.char_indices() {
        if units >= utf16 {
            return index;
        }
        units += character.len_utf16();
    }
    value.len()
}

/// Converts a byte offset in `value` into UTF-16 code units.
fn utf16_offset(value: &str, byte: usize) -> usize {
    let byte = byte.min(value.len());
    let mut boundary = byte;
    while !value.is_char_boundary(boundary) {
        boundary -= 1;
    }
    value[..boundary].encode_utf16().count()
}

/// Sets a text control's value for scripts (`value` setter). Returns
/// `Ok(false)` when `node` is not a textarea.
pub(crate) fn set_script_textarea_value(
    document: &mut Document,
    node: NodeID,
    value: String,
) -> JsResult<bool> {
    if document.text_control_kind(node) != Some(TextControlKind::MultiLine) {
        return Ok(false);
    }
    document.set_textarea_value(node, value);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_round_trip_through_utf16() {
        let value = "a😀é";
        assert_eq!(utf16_offset(value, 1), 1);
        assert_eq!(utf16_offset(value, 5), 3);
        assert_eq!(byte_offset(value, 3), 5);
        assert_eq!(byte_offset(value, 99), value.len());
    }

    #[test]
    fn unknown_encoding_labels_keep_utf8() {
        let mut document = Document::new();
        assert_eq!(document.character_encoding(), "UTF-8");
        document.set_character_encoding("bogus");
        assert_eq!(document.character_encoding(), "UTF-8");
        document.set_character_encoding("ISO-8859-1");
        assert_eq!(document.character_encoding(), "windows-1252");
    }
}
