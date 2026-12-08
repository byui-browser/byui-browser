//! Keyboard, pointer-focus, and text-editing input for a live
//! [`PageSession`].
//!
//! Native shells and automation clients report key presses with
//! [`PageSession::press_key`]. The page sees `keydown` (targeting the
//! focused element), and when no listener cancels it the browser performs
//! the key's default action, which [`PageSession::press_key`] lists.
//!
//! [`KeyOutcome::handled`] tells the shell that the page used the key, so it
//! must not also run a browser shortcut (such as scrolling) for it.
//! Clipboard access stays in the shell: it pastes with
//! [`PageSession::insert_text`] and copies [`TextControlState::selected_text`]
//! from [`PageSession::focused_text_control`].

use html::{NodeID, NodeKind};
use js::{JsResult, Value};
use webapis::editing::{self, CaretMovement, TextControlState, TextEdit, TextGranularity};
use webapis::{ClickModifiers, dispatch_click_at_live_with_modifiers};

use crate::PageSession;

/// Modifier keys held during a key press.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeyModifiers {
    /// Control.
    pub ctrl: bool,
    /// Shift.
    pub shift: bool,
    /// Alt (Option on macOS).
    pub alt: bool,
    /// Meta (Command on macOS, the Windows key elsewhere).
    pub meta: bool,
}

/// A key press reported by a shell or automation client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyInput {
    /// The UI Events `KeyboardEvent.key` value, such as `"a"`, `"A"`,
    /// `" "`, `"Enter"`, `"Backspace"`, or `"ArrowLeft"`.
    pub key: String,
    /// The UI Events `KeyboardEvent.code` value, such as `"KeyA"`.
    pub code: String,
    /// The text the key produces with the current layout and modifiers, if
    /// any. When `None`, a single-character [`Self::key`] is used.
    pub text: Option<String>,
    /// The `KeyboardEvent.location` value: 0 standard, 1 left, 2 right,
    /// 3 numeric keypad.
    pub location: u32,
    /// Modifier keys held during the press.
    pub modifiers: KeyModifiers,
    /// Whether this is an auto-repeat of a held key.
    pub repeat: bool,
}

impl KeyInput {
    /// A press of `key` (a UI Events key value) without modifiers. The code
    /// is derived for letters, digits, and common named keys.
    pub fn new(key: &str) -> Self {
        let code = match key {
            " " => "Space".to_owned(),
            key if key.chars().count() == 1 => {
                let character = key.chars().next().expect("one character");
                if character.is_ascii_alphabetic() {
                    format!("Key{}", character.to_ascii_uppercase())
                } else if character.is_ascii_digit() {
                    format!("Digit{character}")
                } else {
                    String::new()
                }
            }
            named => named.to_owned(),
        };
        Self {
            key: key.to_owned(),
            code,
            text: None,
            location: 0,
            modifiers: KeyModifiers::default(),
            repeat: false,
        }
    }

    /// The text this press inserts, or `None` for a non-character key or a
    /// Ctrl/Cmd shortcut.
    fn inserted_text(&self) -> Option<String> {
        if self.modifiers.ctrl || self.modifiers.meta {
            return None;
        }
        let text = self
            .text
            .clone()
            .or_else(|| (self.key.chars().count() == 1).then(|| self.key.clone()))?;
        (!text.is_empty() && !text.chars().any(char::is_control)).then_some(text)
    }
}

/// What happened to a key press delivered with [`PageSession::press_key`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeyOutcome {
    /// `false` when a `keydown` listener called `preventDefault()`; the
    /// browser must then skip its own handling of the key too.
    pub allowed: bool,
    /// Whether the page performed a default action for the key (text
    /// editing, caret movement, focus navigation, form submission, or
    /// activation), so the browser must not also treat it as a shortcut.
    pub handled: bool,
}

impl PageSession {
    /// Delivers a key press: fires `keydown` at the focused element (or the
    /// Window), then performs the key's default action unless a listener
    /// canceled it:
    ///
    /// | Key | Default action |
    /// | --- | --- |
    /// | printable text (no Ctrl/Cmd) | `keypress`, then insert into the focused text control |
    /// | Backspace / Delete | delete a character (Alt/Ctrl: a word; Cmd on macOS: to the line edge) |
    /// | Arrow keys, Home, End | move the caret; Shift extends the selection |
    /// | Ctrl/Cmd+A | select the focused text control's value |
    /// | Enter | `keypress`; implicit form submission in an `<input>`, a line break in a `<textarea>`, activation of a focused link or button |
    /// | Space | activation of a focused button, checkbox, or radio button |
    /// | Tab / Shift+Tab | sequential focus navigation |
    ///
    /// Microtasks queued by listeners run before this returns.
    pub fn press_key(&self, input: &KeyInput) -> JsResult<KeyOutcome> {
        let modifiers = input.modifiers;
        let allowed = self.dispatch_keydown(
            &input.key,
            &input.code,
            input.location,
            modifiers.ctrl,
            modifiers.shift,
            modifiers.alt,
            modifiers.meta,
            input.repeat,
        )?;
        if !allowed {
            return Ok(KeyOutcome {
                allowed,
                handled: false,
            });
        }
        let handled = self.key_default_action(input)?;
        webapis::run_window_microtasks(&self.window)?;
        webapis::run_window_hashchange_events(&self.window)?;
        Ok(KeyOutcome { allowed, handled })
    }

    /// Delivers a key release: fires `keyup` at the focused element (or the
    /// Window). Returns `false` when a listener canceled it.
    pub fn release_key(&self, input: &KeyInput) -> JsResult<bool> {
        let modifiers = input.modifiers;
        self.dispatch_keyup(
            &input.key,
            &input.code,
            input.location,
            modifiers.ctrl,
            modifiers.shift,
            modifiers.alt,
            modifiers.meta,
            input.repeat,
        )
    }

    /// Types `text` one character at a time, as [`Self::press_key`] and
    /// [`Self::release_key`] would for each character (`'\n'` presses Enter
    /// and `'\t'` presses Tab). Uppercase letters are reported with Shift.
    /// Typing continues after a key starts a navigation, because the
    /// navigation is only requested from the browser; callers that type
    /// Enter should stop sending input to this session afterwards.
    pub fn type_text(&self, text: &str) -> JsResult<()> {
        for character in text.chars() {
            let input = match character {
                '\n' => KeyInput::new("Enter"),
                '\t' => KeyInput::new("Tab"),
                character => {
                    let mut input = KeyInput::new(&character.to_string());
                    input.modifiers.shift = character.is_uppercase();
                    input
                }
            };
            self.press_key(&input)?;
            self.release_key(&input)?;
        }
        Ok(())
    }

    /// Moves focus for a pointer press at `node` (a layout hit test, or
    /// `None` for the page background) and returns the focused element
    /// afterwards. Call this when the button goes down, before
    /// [`Self::dispatch_click_at_with_modifiers`] on release.
    pub fn focus_at(&self, node: Option<NodeID>) -> JsResult<Option<NodeID>> {
        let focused = editing::focus_for_pointer(&self.document, node)?;
        webapis::run_window_microtasks(&self.window)?;
        Ok(focused)
    }

    /// Gives `node` focus as a user action would. Returns `false` when it is
    /// not focusable.
    pub fn focus_element(&self, node: NodeID) -> JsResult<bool> {
        let focused = editing::focus_element(&self.document, node)?;
        webapis::run_window_microtasks(&self.window)?;
        Ok(focused)
    }

    /// The document's focused element (`document.activeElement` when it is
    /// not the body), including focus set by scripts with `focus()`.
    pub fn focused_element(&self) -> Option<NodeID> {
        editing::focused_element(&self.document)
    }

    /// The value, selection, and kind of the focused text control, for
    /// painting its caret and copying its selection.
    pub fn focused_text_control(&self) -> Option<TextControlState> {
        editing::focused_text_control(&self.document)
    }

    /// Inserts `text` into the focused text control as a paste
    /// (`inputType` `insertFromPaste`). Returns `false` when no text control
    /// has focus.
    pub fn insert_text(&self, text: &str) -> JsResult<bool> {
        let handled =
            editing::edit_focused_text_control(&self.document, TextEdit::Paste(text.to_owned()))?;
        webapis::run_window_microtasks(&self.window)?;
        Ok(handled)
    }

    /// Removes the focused text control's selection as a cut and returns the
    /// removed text (for the shell to put on the clipboard). `None` when
    /// nothing is selected or the control is a password field.
    pub fn cut_selection(&self) -> JsResult<Option<String>> {
        let Some(text) = self
            .focused_text_control()
            .and_then(|state| state.selected_text().map(str::to_owned))
        else {
            return Ok(None);
        };
        editing::edit_focused_text_control(&self.document, TextEdit::Cut)?;
        webapis::run_window_microtasks(&self.window)?;
        Ok(Some(text))
    }

    /// Fires a user `click` at the element containing `node` with keyboard
    /// `modifiers` held, then runs its activation behavior: links navigate
    /// (Ctrl/Cmd-click and `target="_blank"` open new tabs), submit buttons
    /// submit their form, and checkboxes toggle. Returns `false` when a
    /// listener called `preventDefault()`.
    pub fn dispatch_click_at_with_modifiers(
        &self,
        node: NodeID,
        modifiers: KeyModifiers,
    ) -> JsResult<Value> {
        let result = dispatch_click_at_live_with_modifiers(
            &self.document,
            node,
            ClickModifiers {
                ctrl_key: modifiers.ctrl,
                shift_key: modifiers.shift,
                alt_key: modifiers.alt,
                meta_key: modifiers.meta,
            },
        );
        webapis::run_window_microtasks(&self.window)?;
        webapis::run_window_hashchange_events(&self.window)?;
        result
    }

    /// Returns the live document as it should be laid out: a copy of
    /// [`Self::live_document`] in which every text control whose value
    /// differs from its markup (typed by the user or set by a script) shows
    /// that value, as its `value` attribute (`<input>`) or text
    /// (`<textarea>`). Node IDs are unchanged.
    pub fn rendering_document(&self) -> html::HTMLDocument {
        let mut rendered = self.live_document();
        let values = self.document.lock().unwrap().control_values();
        for (node, value) in values {
            let name = match rendered.get_node(node).map(|entry| entry.get_kind()) {
                Some(NodeKind::Element(element)) => element.get_name().clone(),
                _ => continue,
            };
            if name == "textarea" {
                set_text_children(&mut rendered, node, value);
            } else if let Err(error) = rendered.set_attribute(node, "value", &value) {
                log::debug!("could not show a control value: {error}");
            }
        }
        rendered
    }

    /// Performs the default action of an uncanceled key press.
    fn key_default_action(&self, input: &KeyInput) -> JsResult<bool> {
        let modifiers = input.modifiers;
        let macos = cfg!(target_os = "macos");
        let command = if macos {
            modifiers.meta
        } else {
            modifiers.ctrl
        };
        let focused = self.focused_element();
        let text_control = self.focused_text_control();

        if let Some(text) = input.inserted_text() {
            let keypress = editing::dispatch_keypress(
                &self.window,
                &self.document,
                &text,
                &input.code,
                modifiers.ctrl,
                modifiers.shift,
                modifiers.alt,
                modifiers.meta,
            )?;
            if text_control.is_none() {
                if text == " "
                    && let Some(node) = focused
                    && self.space_activates(node)
                {
                    if keypress {
                        self.dispatch_click_at_with_modifiers(node, KeyModifiers::default())?;
                    }
                    return Ok(true);
                }
                return Ok(false);
            }
            if keypress {
                editing::edit_focused_text_control(&self.document, TextEdit::InsertText(text))?;
            }
            return Ok(true);
        }

        let word = if macos { modifiers.alt } else { modifiers.ctrl };
        let line = macos && modifiers.meta;
        let granularity = if line {
            TextGranularity::Line
        } else if word {
            TextGranularity::Word
        } else {
            TextGranularity::Character
        };
        let edit = match input.key.as_str() {
            "Tab" if !modifiers.ctrl && !modifiers.meta && !modifiers.alt => {
                editing::move_focus_sequentially(&self.document, modifiers.shift)?;
                return Ok(true);
            }
            "Enter" => {
                let keypress = editing::dispatch_keypress(
                    &self.window,
                    &self.document,
                    "Enter",
                    &input.code,
                    modifiers.ctrl,
                    modifiers.shift,
                    modifiers.alt,
                    modifiers.meta,
                )?;
                let Some(node) = focused else {
                    return Ok(false);
                };
                if !keypress {
                    return Ok(true);
                }
                return match &text_control {
                    Some(state) if state.multiline => editing::edit_focused_text_control(
                        &self.document,
                        TextEdit::InsertLineBreak,
                    ),
                    Some(_) => {
                        editing::submit_implicitly(&self.document, node)?;
                        Ok(true)
                    }
                    None if self.enter_activates(node) => {
                        self.dispatch_click_at_with_modifiers(node, modifiers)?;
                        Ok(true)
                    }
                    None => Ok(false),
                };
            }
            _ if text_control.is_none() => return Ok(false),
            "a" | "A" if command => TextEdit::SelectAll,
            "Backspace" => TextEdit::DeleteBackward(granularity),
            "Delete" => TextEdit::DeleteForward(granularity),
            "ArrowLeft" => TextEdit::Move {
                movement: CaretMovement::Backward(granularity),
                extend: modifiers.shift,
            },
            "ArrowRight" => TextEdit::Move {
                movement: CaretMovement::Forward(granularity),
                extend: modifiers.shift,
            },
            "ArrowUp" => TextEdit::Move {
                movement: if line {
                    CaretMovement::Start
                } else {
                    CaretMovement::Up
                },
                extend: modifiers.shift,
            },
            "ArrowDown" => TextEdit::Move {
                movement: if line {
                    CaretMovement::End
                } else {
                    CaretMovement::Down
                },
                extend: modifiers.shift,
            },
            "Home" => TextEdit::Move {
                movement: if modifiers.ctrl {
                    CaretMovement::Start
                } else {
                    CaretMovement::Backward(TextGranularity::Line)
                },
                extend: modifiers.shift,
            },
            "End" => TextEdit::Move {
                movement: if modifiers.ctrl {
                    CaretMovement::End
                } else {
                    CaretMovement::Forward(TextGranularity::Line)
                },
                extend: modifiers.shift,
            },
            _ => return Ok(false),
        };
        editing::edit_focused_text_control(&self.document, edit)
    }

    /// Whether Enter activates the focused `node`: a link or a button.
    fn enter_activates(&self, node: NodeID) -> bool {
        self.element_kind(node).is_some_and(|(name, kind)| {
            matches!(name.as_str(), "a" | "area" | "button")
                || (name == "input"
                    && matches!(kind.as_str(), "submit" | "image" | "reset" | "button"))
        })
    }

    /// Whether Space activates the focused `node`: a button, checkbox, or
    /// radio button.
    fn space_activates(&self, node: NodeID) -> bool {
        self.element_kind(node).is_some_and(|(name, kind)| {
            name == "button"
                || (name == "input"
                    && matches!(
                        kind.as_str(),
                        "submit" | "image" | "reset" | "button" | "checkbox" | "radio"
                    ))
        })
    }

    /// The local name and lowercase `type` attribute of element `node`.
    fn element_kind(&self, node: NodeID) -> Option<(String, String)> {
        let document = self.document.lock().unwrap();
        let source = document.html_document()?;
        let NodeKind::Element(element) = source.get_node(node)?.get_kind() else {
            return None;
        };
        let kind = element
            .get_attribute("type".into())
            .map(|attribute| attribute.get_value().to_ascii_lowercase())
            .unwrap_or_default();
        Some((element.get_name().clone(), kind))
    }
}

/// Replaces `node`'s children with a single text node holding `text`,
/// reusing an existing text child so node IDs stay stable where possible.
fn set_text_children(document: &mut html::HTMLDocument, node: NodeID, text: String) {
    let children = document
        .get_node(node)
        .map(|entry| entry.get_children().clone())
        .unwrap_or_default();
    let reused = children.iter().copied().find(|child| {
        matches!(
            document.get_node(*child).map(|entry| entry.get_kind()),
            Some(NodeKind::Text(_))
        )
    });
    for child in children {
        if Some(child) != reused {
            document.remove(child);
        }
    }
    match reused {
        Some(child) => {
            if let Some(entry) = document.get_mut_node(child) {
                entry.set_kind(NodeKind::Text(text));
            }
        }
        None => {
            let child = document.push_node(NodeKind::Text(text));
            document.append_child(node, child);
        }
    }
}
