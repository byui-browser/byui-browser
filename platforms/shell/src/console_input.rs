//! State and keyboard editing for the DevTools JavaScript prompt.

use std::collections::VecDeque;
use winit::keyboard::{Key, NamedKey};

/// Editable prompt state, kept outside the painted panel renderer.
#[derive(Default)]
pub(crate) struct ConsoleInput {
    text: String,
    history: VecDeque<String>,
    history_cursor: Option<usize>,
    pub(crate) focused: bool,
}

impl ConsoleInput {
    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    pub(crate) fn reset(&mut self) {
        self.text.clear();
        self.history.clear();
        self.history_cursor = None;
        self.focused = false;
    }

    /// Handles one key while the prompt has focus; returns submitted source.
    pub(crate) fn key(&mut self, key: &Key<&str>) -> Option<String> {
        match key {
            Key::Named(NamedKey::Enter) => {
                let source = std::mem::take(&mut self.text);
                if !source.trim().is_empty() {
                    self.history.push_back(source.clone());
                }
                self.history_cursor = None;
                Some(source)
            }
            Key::Named(NamedKey::Backspace) => {
                self.text.pop();
                None
            }
            Key::Named(NamedKey::Space) => {
                self.text.push(' ');
                None
            }
            Key::Named(NamedKey::ArrowUp) => {
                if !self.history.is_empty() {
                    let index = self
                        .history_cursor
                        .unwrap_or(self.history.len())
                        .saturating_sub(1);
                    self.history_cursor = Some(index);
                    self.text = self.history[index].clone();
                }
                None
            }
            Key::Named(NamedKey::ArrowDown) => {
                if let Some(index) = self.history_cursor {
                    if index + 1 < self.history.len() {
                        self.history_cursor = Some(index + 1);
                        self.text = self.history[index + 1].clone();
                    } else {
                        self.history_cursor = None;
                        self.text.clear();
                    }
                }
                None
            }
            Key::Character(text) if !text.chars().any(char::is_control) => {
                self.text.push_str(text);
                self.history_cursor = None;
                None
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_accepts_commands_and_recalls_history() {
        let mut input = ConsoleInput::default();
        input.key(&Key::Character("pageValue"));
        assert_eq!(
            input.key(&Key::Named(NamedKey::Enter)),
            Some("pageValue".into())
        );
        input.key(&Key::Named(NamedKey::ArrowUp));
        assert_eq!(input.text(), "pageValue");
    }
}
