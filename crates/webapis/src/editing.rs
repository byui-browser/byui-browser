//! User focus and text editing for form controls.
//!
//! These functions are the browser side of interaction with a live
//! document: pointer focus, sequential (Tab) focus navigation, typing and
//! caret movement in text controls (`<input>` text-like types and
//! `<textarea>`), and implicit form submission. They operate on the shared
//! document registered with
//! [`register_shared_document_with_location`](crate::register_shared_document_with_location)
//! and fire the same events a browser does:
//!
//! - focus changes fire `blur`/`focus` (see `Element.focus()`), and leaving a
//!   text control whose value the user changed fires a bubbling `change`;
//! - each value change fires a cancelable `beforeinput` and then an `input`
//!   [`InputEvent`](crate::input_event_constructor) with the standard
//!   `inputType` and `data`; canceling `beforeinput` leaves the value alone;
//! - [`dispatch_keypress`] fires the legacy `keypress` event.
//!
//! Values and selections are stored in the document, so scripts read typed
//! text through `input.value`, `textarea.value`, and `selectionStart` /
//! `selectionEnd` (inputs). Selection offsets in this API are byte offsets
//! into the value; the DOM exposes UTF-16 offsets.
//!
//! Limitations: caret movement is by Unicode scalar value rather than
//! grapheme cluster; word boundaries are runs of alphanumeric characters;
//! up/down movement in a `<textarea>` uses logical lines and character
//! columns rather than the laid-out, soft-wrapped lines; IME composition and
//! undo are not supported; `change` is not fired when a script blurs a
//! control.

use std::ops::Range;
use std::sync::{Arc, Mutex};

use html::NodeID;
use js::{JsResult, Object, Value};

use crate::document::{Document, TextControlKind};
use crate::element::form_submission::implicit_submission;
use crate::element::{blur_element, focus_node, is_focusable, wrap_element};
use crate::event::{dispatch_event_at, input_event_constructor};

/// The editing state of a focused text control, for painting its caret and
/// selection and for copying selected text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextControlState {
    /// The `<input>` or `<textarea>` element.
    pub node: NodeID,
    /// The control's current value (what `value` returns to scripts).
    pub value: String,
    /// The selected byte range of [`Self::value`]; empty for a caret.
    pub selection: Range<usize>,
    /// Whether the selection was extended backwards, so the caret (the
    /// selection's focus) is at `selection.start`.
    pub backward: bool,
    /// Whether the control is a multi-line `<textarea>`.
    pub multiline: bool,
    /// Whether the control is an `<input type=password>`, which displays one
    /// bullet per character.
    pub password: bool,
}

impl TextControlState {
    /// The byte offset of the caret: the selection's focus end.
    pub fn caret(&self) -> usize {
        if self.backward {
            self.selection.start
        } else {
            self.selection.end
        }
    }

    /// The selected text, or `None` for a collapsed selection. Password
    /// controls never expose their text.
    pub fn selected_text(&self) -> Option<&str> {
        (!self.selection.is_empty() && !self.password)
            .then(|| self.value.get(self.selection.clone()))
            .flatten()
    }
}

/// How far a caret movement or deletion reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextGranularity {
    /// One character.
    Character,
    /// To the next word boundary.
    Word,
    /// To the start or end of the current line.
    Line,
}

/// A caret movement in a text control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaretMovement {
    /// Toward the start of the value.
    Backward(TextGranularity),
    /// Toward the end of the value.
    Forward(TextGranularity),
    /// To the previous line of a `<textarea>` (the start of an `<input>`).
    Up,
    /// To the next line of a `<textarea>` (the end of an `<input>`).
    Down,
    /// To the start of the value.
    Start,
    /// To the end of the value.
    End,
}

/// A user edit applied to the focused text control.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextEdit {
    /// Replaces the selection with typed text (`inputType` `insertText`).
    InsertText(String),
    /// Replaces the selection with pasted text (`insertFromPaste`).
    Paste(String),
    /// Inserts a line break in a `<textarea>` (`insertLineBreak`).
    InsertLineBreak,
    /// Deletes the selection, or backwards from the caret
    /// (`deleteContentBackward`, `deleteWordBackward`,
    /// `deleteSoftLineBackward`).
    DeleteBackward(TextGranularity),
    /// Deletes the selection, or forwards from the caret
    /// (`deleteContentForward`, `deleteWordForward`,
    /// `deleteSoftLineForward`).
    DeleteForward(TextGranularity),
    /// Deletes the selection after it was copied (`deleteByCut`).
    Cut,
    /// Moves the caret, extending the selection when `extend` is `true`.
    Move {
        /// Where the caret goes.
        movement: CaretMovement,
        /// Whether the selection's anchor stays put (Shift held).
        extend: bool,
    },
    /// Selects the whole value.
    SelectAll,
}

/// Returns the document's focused element, if it is still connected.
pub fn focused_element(document: &Arc<Mutex<Document>>) -> Option<NodeID> {
    let document = document.lock().unwrap();
    document
        .focused_element()
        .filter(|node| document.is_connected(*node))
}

/// Returns the editing state of `node` when it is a text control.
pub fn text_control_state(
    document: &Arc<Mutex<Document>>,
    node: NodeID,
) -> Option<TextControlState> {
    let mut document = document.lock().unwrap();
    let kind = document.text_control_kind(node)?;
    let value = document.text_control_value(node)?;
    let (start, end, backward) = document.text_control_selection(node)?;
    Some(TextControlState {
        node,
        value,
        selection: start..end,
        backward,
        multiline: kind == TextControlKind::MultiLine,
        password: kind == (TextControlKind::SingleLine { password: true }),
    })
}

/// Returns the editing state of the focused element when it is a text
/// control.
pub fn focused_text_control(document: &Arc<Mutex<Document>>) -> Option<TextControlState> {
    text_control_state(document, focused_element(document)?)
}

/// Moves focus for a pointer press on `node` (a layout hit test).
///
/// The nearest focusable inclusive ancestor of `node` gains focus; a press
/// on something that is not focusable (or `None`, the page background)
/// blurs the focused element. A text control that gains focus this way
/// keeps its previous caret, or puts it at the end of its value. Returns the
/// element that has focus afterwards.
pub fn focus_for_pointer(
    document: &Arc<Mutex<Document>>,
    node: Option<NodeID>,
) -> JsResult<Option<NodeID>> {
    let target = node.and_then(|node| {
        let locked = document.lock().unwrap();
        let source = locked.html_document()?;
        let mut current = Some(node);
        while let Some(id) = current {
            if is_focusable(&locked, id) {
                return Some(id);
            }
            current = source.get_node(id).and_then(|entry| entry.get_parent());
        }
        None
    });
    match target {
        Some(target) => {
            focus_element(document, target)?;
        }
        None => {
            if let Some(previous) = focused_element(document) {
                commit_change(document, previous)?;
                blur_element(document, previous)?;
            }
        }
    }
    Ok(focused_element(document))
}

/// Gives `node` focus as a user action would, firing `change` on a text
/// control that loses focus after the user changed its value, then `blur`
/// and `focus`. Returns `false` when `node` is not focusable.
pub fn focus_element(document: &Arc<Mutex<Document>>, node: NodeID) -> JsResult<bool> {
    let previous = focused_element(document);
    if previous == Some(node) {
        return Ok(true);
    }
    if !is_focusable(&document.lock().unwrap(), node) {
        return Ok(false);
    }
    if let Some(previous) = previous {
        commit_change(document, previous)?;
    }
    let focused = focus_node(document, node)?;
    if focused {
        let mut locked = document.lock().unwrap();
        if locked.text_control_kind(node).is_some() {
            locked.place_caret_at_end(node);
            let value = locked.text_control_value(node).unwrap_or_default();
            locked.remember_focus_value(node, value);
        }
    }
    Ok(focused)
}

/// Fires `change` at `node` when it is a text control whose value differs
/// from the value it had when it gained focus.
fn commit_change(document: &Arc<Mutex<Document>>, node: NodeID) -> JsResult<()> {
    let changed = {
        let mut locked = document.lock().unwrap();
        let Some(before) = locked.take_focus_value(node) else {
            return Ok(());
        };
        locked
            .text_control_value(node)
            .is_some_and(|now| now != before)
    };
    if changed {
        fire_simple(document, node, "change", true)?;
    }
    Ok(())
}

/// Moves focus to the next (or, when `backward`, previous) element in
/// sequential focus order, as Tab and Shift+Tab do.
///
/// Elements with a positive `tabindex` come first in increasing order, then
/// focusable elements with `tabindex` 0 or none in tree order; negative
/// `tabindex` elements are skipped. Focus wraps around. Returns the newly
/// focused element, or `None` when nothing is focusable.
pub fn move_focus_sequentially(
    document: &Arc<Mutex<Document>>,
    backward: bool,
) -> JsResult<Option<NodeID>> {
    let order = {
        let locked = document.lock().unwrap();
        let Some(source) = locked.html_document() else {
            return Ok(None);
        };
        let mut positive = Vec::new();
        let mut natural = Vec::new();
        let mut stack = vec![*source.get_root()];
        while let Some(node) = stack.pop() {
            let Some(entry) = source.get_node(node) else {
                continue;
            };
            if let Some(element) = locked.element_snapshot(node)
                && is_focusable(&locked, node)
            {
                match element
                    .get_attribute("tabindex")
                    .and_then(|value| value.trim().parse::<i32>().ok())
                {
                    Some(index) if index < 0 => {}
                    Some(index) if index > 0 => positive.push((index, node)),
                    _ => natural.push(node),
                }
            }
            stack.extend(entry.get_children().iter().rev().copied());
        }
        positive.sort_by_key(|(index, _)| *index);
        positive
            .into_iter()
            .map(|(_, node)| node)
            .chain(natural)
            .collect::<Vec<_>>()
    };
    if order.is_empty() {
        return Ok(None);
    }
    let current = focused_element(document).and_then(|node| order.iter().position(|n| *n == node));
    let next = match (current, backward) {
        (None, false) => 0,
        (None, true) => order.len() - 1,
        (Some(index), false) => (index + 1) % order.len(),
        (Some(index), true) => (index + order.len() - 1) % order.len(),
    };
    let target = order[next];
    focus_element(document, target)?;
    // Keyboard focus selects a text control's whole value, as browsers do.
    if let Some(state) = text_control_state(document, target) {
        document
            .lock()
            .unwrap()
            .set_text_control_selection(target, (0, state.value.len()), false);
    }
    Ok(focused_element(document))
}

/// Performs implicit submission for the focused element's form, as Enter in
/// a single-line text field does: the form's default button is clicked, or
/// the form is submitted when it has no default button and at most one text
/// field. Returns whether a submission was attempted.
pub fn submit_implicitly(document: &Arc<Mutex<Document>>, node: NodeID) -> JsResult<bool> {
    commit_change(document, node)?;
    let submitted = implicit_submission(document, node)?;
    if !submitted {
        // The value stays the committed baseline for a later `change`.
        let mut locked = document.lock().unwrap();
        if let Some(value) = locked.text_control_value(node) {
            locked.remember_focus_value(node, value);
        }
    }
    Ok(submitted)
}

/// Applies `edit` to the focused text control.
///
/// Returns `false` when no text control has focus. Read-only and disabled
/// controls accept caret movement and selection but no value changes.
/// Inserted text is truncated to the control's `maxlength` (in UTF-16 code
/// units), and line breaks are removed from text inserted into an
/// `<input>`. Value changes fire `beforeinput` (cancelable) and `input`.
pub fn edit_focused_text_control(
    document: &Arc<Mutex<Document>>,
    edit: TextEdit,
) -> JsResult<bool> {
    let Some(state) = focused_text_control(document) else {
        return Ok(false);
    };
    let node = state.node;
    let (read_only, max_length) = {
        let locked = document.lock().unwrap();
        let element = locked.element_snapshot(node);
        let read_only = element.as_ref().is_some_and(|element| {
            element.get_attribute("readonly").is_some()
                || element.get_attribute("disabled").is_some()
        });
        let max_length = element
            .as_ref()
            .and_then(|element| element.get_attribute("maxlength"))
            .and_then(|value| value.trim().parse::<usize>().ok());
        (read_only, max_length)
    };
    let value = &state.value;
    let (start, end) = (state.selection.start, state.selection.end);
    let caret = state.caret();
    let anchor = if state.backward { end } else { start };

    let change = match edit {
        TextEdit::Move { movement, extend } => {
            let collapsed = start == end;
            let target = match movement {
                // Without Shift, a non-empty selection collapses to its edge.
                CaretMovement::Backward(TextGranularity::Character) if !extend && !collapsed => {
                    start
                }
                CaretMovement::Forward(TextGranularity::Character) if !extend && !collapsed => end,
                _ => move_caret(value, caret, movement, state.multiline),
            };
            let (new_start, new_end, backward) = if extend {
                (anchor.min(target), anchor.max(target), target < anchor)
            } else {
                (target, target, false)
            };
            document.lock().unwrap().set_text_control_selection(
                node,
                (new_start, new_end),
                backward,
            );
            return Ok(true);
        }
        TextEdit::SelectAll => {
            document
                .lock()
                .unwrap()
                .set_text_control_selection(node, (0, value.len()), false);
            return Ok(true);
        }
        _ if read_only => return Ok(true),
        TextEdit::InsertText(text) => Some(("insertText", Some(text), start..end)),
        TextEdit::Paste(text) => Some(("insertFromPaste", Some(text), start..end)),
        TextEdit::InsertLineBreak if state.multiline => {
            Some(("insertLineBreak", Some("\n".to_owned()), start..end))
        }
        TextEdit::InsertLineBreak => None,
        TextEdit::Cut => (start != end).then_some(("deleteByCut", None, start..end)),
        TextEdit::DeleteBackward(granularity) => {
            let range = if start != end {
                start..end
            } else {
                move_caret(
                    value,
                    caret,
                    CaretMovement::Backward(granularity),
                    state.multiline,
                )..caret
            };
            let input_type = match granularity {
                TextGranularity::Character => "deleteContentBackward",
                TextGranularity::Word => "deleteWordBackward",
                TextGranularity::Line => "deleteSoftLineBackward",
            };
            (!range.is_empty()).then_some((input_type, None, range))
        }
        TextEdit::DeleteForward(granularity) => {
            let range = if start != end {
                start..end
            } else {
                caret
                    ..move_caret(
                        value,
                        caret,
                        CaretMovement::Forward(granularity),
                        state.multiline,
                    )
            };
            let input_type = match granularity {
                TextGranularity::Character => "deleteContentForward",
                TextGranularity::Word => "deleteWordForward",
                TextGranularity::Line => "deleteSoftLineForward",
            };
            (!range.is_empty()).then_some((input_type, None, range))
        }
    };
    let Some((input_type, data, range)) = change else {
        return Ok(true);
    };
    let data = data.map(|text| {
        let text = if state.multiline {
            text.replace("\r\n", "\n").replace('\r', "\n")
        } else {
            text.chars().filter(|c| !matches!(c, '\n' | '\r')).collect()
        };
        match max_length {
            Some(max) => {
                let remaining = value[..range.start].encode_utf16().count()
                    + value[range.end..].encode_utf16().count();
                let available = max.saturating_sub(remaining);
                let mut units = 0;
                text.chars()
                    .take_while(|c| {
                        units += c.len_utf16();
                        units <= available
                    })
                    .collect()
            }
            None => text,
        }
    });
    if data.as_deref() == Some("") && range.is_empty() {
        // Nothing fits under maxlength, or nothing to insert.
        return Ok(true);
    }
    let data_value = data.clone().map_or(Value::Null, Value::String);
    if !fire_input_event(
        document,
        node,
        "beforeinput",
        input_type,
        data_value.clone(),
        true,
    )? {
        return Ok(true);
    }
    let inserted = data.unwrap_or_default();
    let mut new_value = String::with_capacity(value.len() + inserted.len());
    new_value.push_str(&value[..range.start]);
    new_value.push_str(&inserted);
    new_value.push_str(&value[range.end..]);
    let caret = range.start + inserted.len();
    document
        .lock()
        .unwrap()
        .set_text_control_state(node, new_value, (caret, caret), false);
    fire_input_event(document, node, "input", input_type, data_value, false)?;
    Ok(true)
}

/// Fires a trusted `keypress` for a key that produces `key` (a character or
/// `"Enter"`) at the focused element, then the Window, unless propagation is
/// stopped. Returns `false` when a listener canceled it.
///
/// `window` is the page's Window object; the event shares the keyboard
/// event shape of `keydown` (`key`, `code`, modifier flags) plus the legacy
/// `charCode`, `keyCode`, and `which` set to the character's code point.
#[allow(clippy::too_many_arguments)]
pub fn dispatch_keypress(
    window: &Object,
    document: &Arc<Mutex<Document>>,
    key: &str,
    code: &str,
    ctrl_key: bool,
    shift_key: bool,
    alt_key: bool,
    meta_key: bool,
) -> JsResult<bool> {
    let Some(Value::Function(create)) = window.get("__createKeydownEvent") else {
        return Ok(true);
    };
    let event = create.call(&[
        Value::String(key.into()),
        Value::String(code.into()),
        Value::Number(0.0),
        Value::Boolean(ctrl_key),
        Value::Boolean(shift_key),
        Value::Boolean(alt_key),
        Value::Boolean(meta_key),
        Value::Boolean(false),
    ])?;
    let Value::Object(event_object) = &event else {
        return Ok(true);
    };
    event_object.set("type", Value::String("keypress".into()));
    let char_code = if key == "Enter" {
        13
    } else {
        key.chars().next().map_or(0, u32::from)
    };
    for property in ["charCode", "keyCode", "which"] {
        event_object.set(property, Value::Number(f64::from(char_code)));
    }
    let mut allowed = true;
    if let Some(node) = focused_element(document)
        && let Value::Object(target) = wrap_element(document, node)?
    {
        let snapshot = document.lock().unwrap().clone();
        allowed &= !matches!(
            dispatch_event_at(&snapshot, Some(node), &target, std::slice::from_ref(&event))?,
            Value::Boolean(false)
        );
        if matches!(
            event_object.get("__stopPropagation"),
            Some(Value::Boolean(true))
        ) {
            return Ok(allowed);
        }
    }
    if let Some(Value::Function(dispatch)) = window.get("__dispatchKeydownAtWindow") {
        allowed &= !matches!(dispatch.call(&[event])?, Value::Boolean(false));
    }
    Ok(allowed)
}

/// Fires an `InputEvent` named `event_type`; returns `false` when a
/// listener canceled it.
fn fire_input_event(
    document: &Arc<Mutex<Document>>,
    node: NodeID,
    event_type: &str,
    input_type: &str,
    data: Value,
    cancelable: bool,
) -> JsResult<bool> {
    let Value::Object(target) = wrap_element(document, node)? else {
        return Ok(true);
    };
    let options = Object::new();
    options.set("bubbles", Value::Boolean(true));
    options.set("cancelable", Value::Boolean(cancelable));
    options.set("inputType", Value::String(input_type.into()));
    options.set("data", data);
    let event =
        input_event_constructor(&[Value::String(event_type.into()), Value::Object(options)])?;
    let snapshot = document.lock().unwrap().clone();
    Ok(!matches!(
        dispatch_event_at(&snapshot, Some(node), &target, &[event])?,
        Value::Boolean(false)
    ))
}

fn fire_simple(
    document: &Arc<Mutex<Document>>,
    node: NodeID,
    event_type: &str,
    bubbles: bool,
) -> JsResult<()> {
    let Value::Object(target) = wrap_element(document, node)? else {
        return Ok(());
    };
    let event = crate::event::event_object(event_type.to_owned(), bubbles, false);
    let snapshot = document.lock().unwrap().clone();
    dispatch_event_at(&snapshot, Some(node), &target, &[Value::Object(event)])?;
    Ok(())
}

/// Returns where the caret at byte `caret` moves to.
fn move_caret(value: &str, caret: usize, movement: CaretMovement, multiline: bool) -> usize {
    let caret = caret.min(value.len());
    let line_start = |at: usize| {
        if multiline {
            value[..at].rfind('\n').map_or(0, |index| index + 1)
        } else {
            0
        }
    };
    let line_end = |at: usize| {
        if multiline {
            value[at..]
                .find('\n')
                .map_or(value.len(), |index| at + index)
        } else {
            value.len()
        }
    };
    match movement {
        CaretMovement::Start => 0,
        CaretMovement::End => value.len(),
        CaretMovement::Backward(TextGranularity::Character) => value[..caret]
            .char_indices()
            .next_back()
            .map_or(0, |(index, _)| index),
        CaretMovement::Forward(TextGranularity::Character) => value[caret..]
            .chars()
            .next()
            .map_or(value.len(), |c| caret + c.len_utf8()),
        CaretMovement::Backward(TextGranularity::Word) => {
            let mut position = caret;
            let before: Vec<(usize, char)> = value[..caret].char_indices().collect();
            let mut index = before.len();
            while index > 0 && !before[index - 1].1.is_alphanumeric() {
                index -= 1;
            }
            while index > 0 && before[index - 1].1.is_alphanumeric() {
                index -= 1;
            }
            if index < before.len() {
                position = before[index].0;
            }
            if index == 0 { 0 } else { position }
        }
        CaretMovement::Forward(TextGranularity::Word) => {
            let mut position = caret;
            let mut chars = value[caret..].char_indices().peekable();
            while let Some((_, c)) = chars.peek().copied() {
                if c.is_alphanumeric() {
                    break;
                }
                chars.next();
            }
            while let Some((_, c)) = chars.peek().copied() {
                if !c.is_alphanumeric() {
                    break;
                }
                chars.next();
            }
            position += chars
                .peek()
                .map_or(value.len() - caret, |(index, _)| *index);
            position
        }
        CaretMovement::Backward(TextGranularity::Line) => line_start(caret),
        CaretMovement::Forward(TextGranularity::Line) => line_end(caret),
        CaretMovement::Up | CaretMovement::Down if !multiline => {
            if movement == CaretMovement::Up {
                0
            } else {
                value.len()
            }
        }
        CaretMovement::Up => {
            let start = line_start(caret);
            if start == 0 {
                return 0;
            }
            let column = value[start..caret].chars().count();
            let previous_start = line_start(start - 1);
            advance_chars(value, previous_start, column, start - 1)
        }
        CaretMovement::Down => {
            let end = line_end(caret);
            if end == value.len() {
                return value.len();
            }
            let column = value[line_start(caret)..caret].chars().count();
            let next_start = end + 1;
            advance_chars(value, next_start, column, line_end(next_start))
        }
    }
}

/// Moves `count` characters forward from `start`, stopping at `limit`.
fn advance_chars(value: &str, start: usize, count: usize, limit: usize) -> usize {
    value[start..limit]
        .char_indices()
        .nth(count)
        .map_or(limit, |(index, _)| start + index)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_and_line_movement() {
        let value = "hello big world";
        let word_back = CaretMovement::Backward(TextGranularity::Word);
        let word_forward = CaretMovement::Forward(TextGranularity::Word);
        assert_eq!(move_caret(value, value.len(), word_back, false), 10);
        assert_eq!(move_caret(value, 10, word_back, false), 6);
        assert_eq!(move_caret(value, 0, word_forward, false), 5);
        assert_eq!(move_caret(value, 5, word_forward, false), 9);
        let text = "ab\ncdef\ng";
        assert_eq!(move_caret(text, 5, CaretMovement::Up, true), 2);
        assert_eq!(move_caret(text, 1, CaretMovement::Down, true), 4);
        assert_eq!(move_caret(text, 7, CaretMovement::Down, true), 9);
        assert_eq!(
            move_caret(
                text,
                5,
                CaretMovement::Backward(TextGranularity::Line),
                true
            ),
            3
        );
        assert_eq!(
            move_caret(text, 5, CaretMovement::Forward(TextGranularity::Line), true),
            7
        );
    }

    #[test]
    fn character_movement_respects_multibyte_characters() {
        let value = "aé😀";
        assert_eq!(
            move_caret(
                value,
                value.len(),
                CaretMovement::Backward(TextGranularity::Character),
                false
            ),
            3
        );
        assert_eq!(
            move_caret(
                value,
                1,
                CaretMovement::Forward(TextGranularity::Character),
                false
            ),
            3
        );
    }
}
