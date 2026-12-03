//! Modular, shell-local view model and renderer for the DevTools Storage tab.
//!
//! The panel owns only presentation state. Storage backends provide snapshots
//! through [`StoragePanel::set_snapshot`] and execute the action intents
//! returned by [`StoragePanel::click`] or [`StoragePanel::key`].
//!
//! Add and Edit are collected by a small inline form (a Key and a Value
//! field) drawn along the bottom of the table: the Add button opens it empty,
//! and a double-click (or Enter) on a row opens it with that row's values.
//! Enter saves, Escape cancels, and Tab switches fields. Values are edited as
//! plain text; there is no cursor movement or selection inside a field.

use ab_glyph::FontVec;
use tiny_skia::{Color, PathBuilder, Pixmap, Rect, Transform};
use winit::keyboard::{Key, NamedKey};

use crate::storage_source::StorageEdit;
use crate::toolbar;

const TOOLBAR_HEIGHT: f32 = 38.0;
const TABLE_HEADING: f32 = 26.0;
const ROW_HEIGHT: f32 = 25.0;
const TREE_ROW_HEIGHT: f32 = 29.0;
/// Height of the tree's "N categories" footer; tree rows stop above it.
const TREE_FOOTER_HEIGHT: f32 = 26.0;
const LEFT_MIN: f32 = 180.0;
const LEFT_MAX: f32 = 280.0;
const FILTER_WIDTH: f32 = 240.0;
const TEXT_SIZE: f32 = 12.5;
/// Height of the inline key/value editor bar, in logical pixels.
const EDITOR_HEIGHT: f32 = 38.0;
/// Shown in the table when the selection has no rows.
const EMPTY_MESSAGE: &str = "No data present for selected host";
/// Most characters of one label or cell drawn; longer text is clipped anyway.
const MAX_DRAWN_CHARS: usize = 512;
/// Shown after the label of a category the backend cannot read.
const UNAVAILABLE_SUFFIX: &str = " (unavailable)";

/// Storage family represented in the inspector tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum StorageCategory {
    /// Cache Storage; unavailable until the browser backend exposes it.
    CacheStorage,
    /// Cookies for a host.
    Cookies,
    /// IndexedDB databases; unavailable until the browser backend exposes it.
    IndexedDb,
    /// Origin-scoped local storage.
    LocalStorage,
    /// Tab-session-scoped session storage.
    SessionStorage,
}

impl StorageCategory {
    /// Categories in the order shown in the tree.
    pub(crate) const ALL: [Self; 5] = [
        Self::CacheStorage,
        Self::Cookies,
        Self::IndexedDb,
        Self::LocalStorage,
        Self::SessionStorage,
    ];

    /// Human-readable tree label.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::CacheStorage => "Cache Storage",
            Self::Cookies => "Cookies",
            Self::IndexedDb => "Indexed DB",
            Self::LocalStorage => "Local Storage",
            Self::SessionStorage => "Session Storage",
        }
    }

    const fn initially_available(self) -> bool {
        !matches!(self, Self::CacheStorage | Self::IndexedDb)
    }
}

/// Availability or load result for a category or origin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StorageState {
    /// The backend supports this scope; it may contain no rows.
    Available,
    /// This storage type is not implemented by the current browser backend.
    Unavailable(String),
    /// Reading the scope failed.
    Error(String),
}

/// One key/value item shown in the Storage table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StorageRow {
    /// Display key or record identifier.
    pub(crate) key: String,
    /// Display value or short record summary.
    pub(crate) value: String,
    /// Optional category-specific fields, such as cookie attributes.
    pub(crate) extra: Vec<String>,
}

impl StorageRow {
    /// Creates a key/value row for local or session storage.
    pub(crate) fn new(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: value.into(),
            extra: Vec::new(),
        }
    }

    /// Creates a cookie row with the attributes exposed by the storage model.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn cookie(
        name: impl Into<String>,
        value: impl Into<String>,
        domain: impl Into<String>,
        path: impl Into<String>,
        expires: impl Into<String>,
        http_only: bool,
        secure: bool,
        same_site: impl Into<String>,
    ) -> Self {
        Self {
            key: name.into(),
            value: value.into(),
            extra: vec![
                domain.into(),
                path.into(),
                expires.into(),
                http_only.to_string(),
                secure.to_string(),
                same_site.into(),
            ],
        }
    }
}

/// Snapshot for one storage origin under a category.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StorageOriginSnapshot {
    /// Host or origin label shown in the tree.
    pub(crate) origin: String,
    /// Whether the origin was read successfully.
    pub(crate) state: StorageState,
    /// Entries currently available for this origin.
    pub(crate) rows: Vec<StorageRow>,
}

/// Snapshot for a category and all of its origins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StorageCategorySnapshot {
    /// Storage family this snapshot describes.
    pub(crate) category: StorageCategory,
    /// Category-level read status, used when no origin can be listed.
    pub(crate) state: StorageState,
    /// Available hosts or origins.
    pub(crate) origins: Vec<StorageOriginSnapshot>,
}

/// Immutable data passed from a browser storage backend to the view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StorageSnapshot {
    /// One snapshot per category. Missing categories render as empty when
    /// implemented or unavailable when not yet supported.
    pub(crate) categories: Vec<StorageCategorySnapshot>,
}

impl Default for StorageSnapshot {
    fn default() -> Self {
        Self {
            categories: StorageCategory::ALL
                .into_iter()
                .map(|category| StorageCategorySnapshot {
                    category,
                    state: if category.initially_available() {
                        StorageState::Available
                    } else {
                        StorageState::Unavailable(
                            "This storage type is not available yet".to_owned(),
                        )
                    },
                    origins: Vec::new(),
                })
                .collect(),
        }
    }
}

/// Scope to which a clear action applies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StorageClearScope {
    /// Clear one origin under one category.
    Origin {
        /// Storage family.
        category: StorageCategory,
        /// Selected origin.
        origin: String,
    },
    /// Clear every origin under a category.
    Category(StorageCategory),
}

/// Operation requested by the Storage view. The integration layer performs
/// the operation and supplies a new snapshot after it completes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StorageActionIntent {
    /// Reload storage names and values from the backend.
    Refresh {
        /// Optional selected category; `None` means refresh all categories.
        category: Option<StorageCategory>,
        /// Optional selected origin within the category.
        origin: Option<String>,
    },
    /// Ask the integration layer to collect a new key and value, then insert.
    Add {
        /// Storage family.
        category: StorageCategory,
        /// Selected origin.
        origin: String,
    },
    /// Replace a selected row's key or value.
    Edit {
        /// Storage family.
        category: StorageCategory,
        /// Selected origin.
        origin: String,
        /// Current key and value, supplied to an edit form.
        row: StorageRow,
    },
    /// Delete one selected row.
    Delete {
        /// Storage family.
        category: StorageCategory,
        /// Selected origin.
        origin: String,
        /// Key to delete.
        key: String,
    },
    /// Clear a selected origin or all items in a category.
    Clear(StorageClearScope),
}

/// Click outcome used by the shell's normal input dispatcher.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StorageClick {
    /// A selection, expansion, or toolbar state changed.
    Changed,
    /// The filter was clicked and should receive character input.
    FocusFilter,
    /// A storage backend operation should be performed by the integration.
    Action(StorageActionIntent),
    /// The click was outside Storage controls.
    Ignored,
}

/// Result of offering a pressed key to [`StoragePanel::key`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StorageKeyResult {
    /// The panel does not use this key; the shell routes it as usual.
    Ignored,
    /// The panel consumed the key; the shell should redraw.
    Handled,
    /// The panel consumed the key and the shell should perform the intent.
    /// Add and Edit carry the key and value collected by the inline editor.
    Action(StorageActionIntent, Option<StorageEdit>),
}

/// Field of the inline editor that receives typed text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditorField {
    Key,
    Value,
}

/// Inline form state collecting the key and value for an Add or Edit intent.
#[derive(Clone, Debug, PartialEq, Eq)]
struct StorageEditor {
    /// The Add or Edit intent completed by saving the form.
    intent: StorageActionIntent,
    key: String,
    value: String,
    field: EditorField,
}

impl StorageEditor {
    fn text_mut(&mut self) -> &mut String {
        match self.field {
            EditorField::Key => &mut self.key,
            EditorField::Value => &mut self.value,
        }
    }
}

/// Hit areas of the inline editor, in logical pixels.
#[derive(Clone, Copy)]
struct EditorRects {
    bar: Rect,
    key: Rect,
    value: Rect,
}

#[derive(Clone, Debug)]
struct VisibleTreeRow {
    category: StorageCategory,
    origin: Option<String>,
    depth: usize,
}

/// View state for the Storage tab, independent of browser storage APIs.
pub(crate) struct StoragePanel {
    snapshot: StorageSnapshot,
    bounds: Option<Rect>,
    category: StorageCategory,
    origin: Option<String>,
    expanded: [bool; 5],
    filter: String,
    filter_focused: bool,
    /// Whether the tree/table (not a text field) owns keyboard focus, so
    /// Delete, Backspace, Enter, and the arrow keys act on the selected row.
    table_focused: bool,
    editor: Option<StorageEditor>,
    selected_key: Option<String>,
    tree_offset: usize,
    table_offset: usize,
    visible_tree: Vec<VisibleTreeRow>,
    visible_table: Vec<StorageRow>,
}

impl Default for StoragePanel {
    fn default() -> Self {
        Self::new(StorageSnapshot::default())
    }
}

impl StoragePanel {
    /// Creates a view with the initial empty snapshot. Local/session storage
    /// and cookies are available but empty; IndexedDB and Cache Storage are
    /// explicitly marked unavailable until their backend APIs are added.
    pub(crate) fn new(snapshot: StorageSnapshot) -> Self {
        Self {
            snapshot,
            bounds: None,
            category: StorageCategory::Cookies,
            origin: None,
            expanded: [false, true, false, false, false],
            filter: String::new(),
            filter_focused: false,
            table_focused: false,
            editor: None,
            selected_key: None,
            tree_offset: 0,
            table_offset: 0,
            visible_tree: Vec::new(),
            visible_table: Vec::new(),
        }
    }

    /// Replaces the backend snapshot while retaining a still-valid selection.
    /// An open editor is kept so a background refresh does not discard it.
    pub(crate) fn set_snapshot(&mut self, snapshot: StorageSnapshot) {
        self.snapshot = snapshot;
        if let Some(origin) = &self.origin
            && self.origin_snapshot(&self.category, origin).is_none()
        {
            self.origin = None;
            self.selected_key = None;
        }
        if self.selected_row().is_none() {
            self.selected_key = None;
        }
        self.table_offset = 0;
    }

    /// Current filter text.
    #[cfg(test)]
    pub(crate) fn filter(&self) -> &str {
        &self.filter
    }

    /// Whether keyboard text should be routed into the filter field.
    #[cfg(test)]
    pub(crate) fn filter_focused(&self) -> bool {
        self.filter_focused
    }

    /// Whether the inline key/value editor is open.
    #[cfg(test)]
    pub(crate) fn editing(&self) -> bool {
        self.editor.is_some()
    }

    /// Whether the panel owns keyboard focus: the filter, the editor, or
    /// the tree/table after a click inside the panel.
    pub(crate) fn has_focus(&self) -> bool {
        self.filter_focused || self.table_focused || self.editor.is_some()
    }

    /// Gives the filter field keyboard focus, as a click on it does.
    pub(crate) fn focus_filter(&mut self) {
        self.editor = None;
        self.table_focused = false;
        self.filter_focused = true;
    }

    /// Drops keyboard focus, for example when the user clicks the page or
    /// switches to another DevTools tab. An open editor is cancelled.
    pub(crate) fn blur(&mut self) {
        self.filter_focused = false;
        self.table_focused = false;
        self.editor = None;
    }

    /// Selects `category` and, optionally, one of its origins, as a click in
    /// the tree does. Expands the category when an origin is given.
    #[cfg(test)]
    pub(crate) fn select(&mut self, category: StorageCategory, origin: Option<&str>) {
        self.category = category;
        self.origin = origin.map(str::to_owned);
        self.selected_key = None;
        self.table_offset = 0;
        if origin.is_some() {
            self.expanded[category.index()] = true;
        }
    }

    /// Selects the row with `key` in the table and gives the table focus.
    #[cfg(test)]
    pub(crate) fn select_row(&mut self, key: &str) {
        self.selected_key = Some(key.to_owned());
        self.table_focused = true;
    }

    /// The snapshot currently shown.
    #[cfg(test)]
    pub(crate) fn snapshot(&self) -> &StorageSnapshot {
        &self.snapshot
    }

    /// Center of the filter field from the last draw, in logical pixels.
    #[cfg(test)]
    pub(crate) fn filter_center(&self) -> Option<(f64, f64)> {
        let filter = self.button_rects(self.content_rect(self.bounds?)).filter;
        Some((
            f64::from(filter.left() + filter.width() / 2.0),
            f64::from(filter.top() + filter.height() / 2.0),
        ))
    }

    /// Center of the `index`th visible table row from the last draw.
    #[cfg(test)]
    pub(crate) fn row_center(&self, index: usize) -> Option<(f64, f64)> {
        let bounds = self.bounds?;
        let content = self.content_rect(bounds);
        let top = bounds.top() + TOOLBAR_HEIGHT + TABLE_HEADING + index as f32 * ROW_HEIGHT;
        Some((
            f64::from(content.left() + content.width() / 2.0),
            f64::from(top + ROW_HEIGHT / 2.0),
        ))
    }

    /// Replaces the filter query and resets the table to its first row.
    #[cfg(test)]
    pub(crate) fn set_filter(&mut self, filter: String) {
        self.filter = filter;
        self.table_offset = 0;
        self.selected_key = None;
    }

    /// Appends typed text to the filter when it owns input focus.
    pub(crate) fn append_filter_text(&mut self, text: &str) {
        if self.filter_focused {
            self.filter.push_str(text);
            self.table_offset = 0;
            self.selected_key = None;
        }
    }

    /// Removes one character from the filter when it owns input focus.
    pub(crate) fn backspace_filter(&mut self) {
        if self.filter_focused {
            self.filter.pop();
            self.table_offset = 0;
            self.selected_key = None;
        }
    }

    /// Moves focus away from the filter without changing its value.
    pub(crate) fn blur_filter(&mut self) {
        self.filter_focused = false;
    }

    /// Opens the inline editor to add a row to the selected origin. Returns
    /// whether it opened: an origin of a readable category must be selected.
    pub(crate) fn begin_add(&mut self) -> bool {
        let Some(origin) = self.origin.clone() else {
            return false;
        };
        if self.current_state() != StorageState::Available {
            return false;
        }
        self.open_editor(
            StorageActionIntent::Add {
                category: self.category,
                origin,
            },
            String::new(),
            String::new(),
        );
        true
    }

    /// Opens the inline editor on the selected row, focusing its value.
    /// Returns whether a row was selected.
    pub(crate) fn begin_edit_selected(&mut self) -> bool {
        let Some(intent) = self.edit_selected() else {
            return false;
        };
        let StorageActionIntent::Edit { row, .. } = &intent else {
            return false;
        };
        let (key, value) = (row.key.clone(), row.value.clone());
        self.open_editor(intent, key, value);
        true
    }

    fn open_editor(&mut self, intent: StorageActionIntent, key: String, value: String) {
        let field = if matches!(intent, StorageActionIntent::Add { .. }) {
            EditorField::Key
        } else {
            EditorField::Value
        };
        self.filter_focused = false;
        self.table_focused = false;
        self.editor = Some(StorageEditor {
            intent,
            key,
            value,
            field,
        });
    }

    /// Closes the inline editor without saving; the table keeps focus.
    pub(crate) fn cancel_edit(&mut self) {
        if self.editor.take().is_some() {
            self.table_focused = true;
        }
    }

    /// Closes the editor and returns its intent with the collected key and
    /// value. An empty key is rejected and leaves the editor open.
    pub(crate) fn save_edit(&mut self) -> Option<(StorageActionIntent, StorageEdit)> {
        if self.editor.as_ref()?.key.is_empty() {
            return None;
        }
        let editor = self.editor.take()?;
        self.table_focused = true;
        self.selected_key = Some(editor.key.clone());
        Some((
            editor.intent,
            StorageEdit {
                key: editor.key,
                value: editor.value,
            },
        ))
    }

    /// Whether [`Self::key`] would consume `key` in the current focus state.
    /// The shell uses this to keep a consumed key's release from the page.
    pub(crate) fn captures_key(&self, key: &Key<&str>) -> bool {
        if self.editor.is_some() || self.filter_focused {
            return true;
        }
        if !self.table_focused {
            return false;
        }
        match key {
            Key::Named(NamedKey::Delete | NamedKey::Backspace | NamedKey::Enter) => {
                self.selected_row().is_some()
            }
            Key::Named(NamedKey::ArrowUp | NamedKey::ArrowDown) => !self.current_rows().is_empty(),
            _ => false,
        }
    }

    /// Handles one pressed key. The editor and the filter consume every key
    /// (text, Backspace, Space; Enter/Escape/Tab as documented on the
    /// module); the focused table consumes Delete/Backspace (delete the
    /// selected row), Enter (edit it), and the up/down arrows (move the
    /// selection). Anything else is [`StorageKeyResult::Ignored`].
    pub(crate) fn key(&mut self, key: &Key<&str>) -> StorageKeyResult {
        if !self.captures_key(key) {
            return StorageKeyResult::Ignored;
        }
        if let Some(editor) = &mut self.editor {
            match key {
                Key::Named(NamedKey::Enter) => {
                    return match self.save_edit() {
                        Some((intent, edit)) => StorageKeyResult::Action(intent, Some(edit)),
                        None => StorageKeyResult::Handled,
                    };
                }
                Key::Named(NamedKey::Escape) => self.cancel_edit(),
                Key::Named(NamedKey::Tab) => {
                    editor.field = match editor.field {
                        EditorField::Key => EditorField::Value,
                        EditorField::Value => EditorField::Key,
                    };
                }
                Key::Named(NamedKey::Backspace) => {
                    editor.text_mut().pop();
                }
                Key::Named(NamedKey::Space) => editor.text_mut().push(' '),
                Key::Character(text) if !text.chars().any(char::is_control) => {
                    editor.text_mut().push_str(text);
                }
                _ => {}
            }
            return StorageKeyResult::Handled;
        }
        if self.filter_focused {
            match key {
                Key::Named(NamedKey::Escape | NamedKey::Enter) => self.blur_filter(),
                Key::Named(NamedKey::Backspace) => self.backspace_filter(),
                Key::Named(NamedKey::Space) => self.append_filter_text(" "),
                Key::Character(text) if !text.chars().any(char::is_control) => {
                    self.append_filter_text(text);
                }
                _ => {}
            }
            return StorageKeyResult::Handled;
        }
        match key {
            Key::Named(NamedKey::Delete | NamedKey::Backspace) => self
                .delete_selected_intent()
                .map_or(StorageKeyResult::Handled, |intent| {
                    StorageKeyResult::Action(intent, None)
                }),
            Key::Named(NamedKey::Enter) => {
                self.begin_edit_selected();
                StorageKeyResult::Handled
            }
            Key::Named(NamedKey::ArrowUp) => {
                self.move_selection(-1);
                StorageKeyResult::Handled
            }
            Key::Named(NamedKey::ArrowDown) => {
                self.move_selection(1);
                StorageKeyResult::Handled
            }
            _ => StorageKeyResult::Ignored,
        }
    }

    /// Moves the row selection by `step`, scrolling it into view.
    fn move_selection(&mut self, step: isize) {
        let rows = self.current_rows();
        if rows.is_empty() {
            return;
        }
        let current = self
            .selected_key
            .as_ref()
            .and_then(|key| rows.iter().position(|row| &row.key == key));
        let index = match current {
            Some(index) => index
                .saturating_add_signed(step)
                .min(rows.len().saturating_sub(1)),
            None if step < 0 => rows.len() - 1,
            None => 0,
        };
        self.selected_key = Some(rows[index].key.clone());
        let page = self.table_page_rows().max(1);
        if index < self.table_offset {
            self.table_offset = index;
        } else if index >= self.table_offset + page {
            self.table_offset = index + 1 - page;
        }
    }

    /// Table rows that fit below the heading (and above an open editor).
    fn table_page_rows(&self) -> usize {
        let Some(bounds) = self.bounds else {
            return 0;
        };
        let editor = if self.editor.is_some() {
            EDITOR_HEIGHT
        } else {
            0.0
        };
        let usable = bounds.height() - TOOLBAR_HEIGHT - TABLE_HEADING - editor;
        (usable / ROW_HEIGHT).max(0.0) as usize
    }

    /// The selected row, if it is still shown by the current filter.
    fn selected_row(&self) -> Option<StorageRow> {
        let key = self.selected_key.as_ref()?;
        self.current_rows().into_iter().find(|row| &row.key == key)
    }

    /// A Delete intent for the selected row only (never a Clear).
    fn delete_selected_intent(&self) -> Option<StorageActionIntent> {
        let origin = self.origin.clone()?;
        let row = self.selected_row()?;
        Some(StorageActionIntent::Delete {
            category: self.category,
            origin,
            key: row.key,
        })
    }

    /// Returns an edit intent for the selected row, if any.
    pub(crate) fn edit_selected(&self) -> Option<StorageActionIntent> {
        let category = self.category;
        let origin = self.origin.clone()?;
        let row = self.selected_row()?;
        Some(StorageActionIntent::Edit {
            category,
            origin,
            row,
        })
    }

    /// Clears the selected row, or the selected origin/category when no row
    /// is selected. This is an intent only; the shell can confirm first.
    pub(crate) fn clear_or_delete_intent(&self) -> Option<StorageActionIntent> {
        if let Some(intent) = self.delete_selected_intent() {
            return Some(intent);
        }
        Some(StorageActionIntent::Clear(match &self.origin {
            Some(origin) => StorageClearScope::Origin {
                category: self.category,
                origin: origin.clone(),
            },
            None => StorageClearScope::Category(self.category),
        }))
    }

    /// Returns an explicit refresh intent for the current selection.
    pub(crate) fn refresh_intent(&self) -> StorageActionIntent {
        StorageActionIntent::Refresh {
            category: Some(self.category),
            origin: self.origin.clone(),
        }
    }

    /// Handles one primary click using the most recent drawing bounds.
    ///
    /// A click inside the panel gives it keyboard focus (the filter when the
    /// filter is clicked, otherwise the tree/table); a click outside drops
    /// focus. The Add button and a double-click on a row open the inline
    /// editor rather than returning an Add/Edit intent: those intents are
    /// returned by [`Self::key`] once the form is saved. A click outside an
    /// open editor cancels it.
    pub(crate) fn click(&mut self, cursor: Option<(f64, f64)>, double_click: bool) -> StorageClick {
        let Some(bounds) = self.bounds else {
            return StorageClick::Ignored;
        };
        let Some((x, y)) = cursor else {
            return StorageClick::Ignored;
        };
        if !contains(bounds, x, y) {
            self.blur();
            return StorageClick::Ignored;
        }
        let content = self.content_rect(bounds);
        if let Some(rects) = self.editor_rects(content) {
            if contains(rects.bar, x, y) {
                if let Some(editor) = &mut self.editor {
                    if contains(rects.key, x, y) {
                        editor.field = EditorField::Key;
                    } else if contains(rects.value, x, y) {
                        editor.field = EditorField::Value;
                    }
                }
                return StorageClick::Changed;
            }
            self.editor = None;
        }
        let left_width = self.left_width(bounds);
        let left_right = bounds.left() + left_width;
        if x < f64::from(left_right) {
            self.filter_focused = false;
            self.table_focused = true;
            return self.click_tree(y, bounds, double_click);
        }
        let buttons = self.button_rects(content);
        if contains(buttons.filter, x, y) {
            self.focus_filter();
            return StorageClick::FocusFilter;
        }
        self.filter_focused = false;
        self.table_focused = true;
        if contains(buttons.add, x, y) {
            return if self.begin_add() {
                StorageClick::Changed
            } else {
                StorageClick::Ignored
            };
        }
        if contains(buttons.delete, x, y) {
            return self
                .clear_or_delete_intent()
                .map_or(StorageClick::Ignored, StorageClick::Action);
        }
        if contains(buttons.refresh, x, y) {
            return StorageClick::Action(self.refresh_intent());
        }
        if y < f64::from(bounds.top() + TOOLBAR_HEIGHT + TABLE_HEADING) {
            return StorageClick::Changed;
        }
        let row = ((y as f32 - bounds.top() - TOOLBAR_HEIGHT - TABLE_HEADING) / ROW_HEIGHT).floor();
        if row < 0.0 {
            return StorageClick::Changed;
        }
        let index = self.table_offset + row as usize;
        let rows = self.current_rows();
        if let Some(entry) = rows.get(index) {
            self.selected_key = Some(entry.key.clone());
            if double_click {
                self.begin_edit_selected();
            }
        } else {
            self.selected_key = None;
        }
        StorageClick::Changed
    }

    fn click_tree(&mut self, y: f64, bounds: Rect, double_click: bool) -> StorageClick {
        if y as f32 >= bounds.bottom() - TREE_FOOTER_HEIGHT {
            return StorageClick::Ignored;
        }
        let row = ((y as f32 - bounds.top() - TOOLBAR_HEIGHT) / TREE_ROW_HEIGHT).floor();
        if row < 0.0 {
            return StorageClick::Ignored;
        }
        let index = self.tree_offset + row as usize;
        let rows = self.tree_rows();
        let Some(item) = rows.get(index).cloned() else {
            return StorageClick::Changed;
        };
        self.category = item.category;
        if let Some(origin) = item.origin {
            self.origin = Some(origin);
            self.selected_key = None;
            self.table_offset = 0;
            if double_click {
                self.expanded[item.category.index()] = true;
            }
        } else {
            self.expanded[item.category.index()] = !self.expanded[item.category.index()];
            self.origin = None;
            self.selected_key = None;
            self.table_offset = 0;
        }
        StorageClick::Changed
    }

    /// Scrolls whichever pane contains `cursor`.
    pub(crate) fn scroll(&mut self, cursor: Option<(f64, f64)>, rows: isize) {
        let Some(bounds) = self.bounds else { return };
        let Some((x, y)) = cursor else { return };
        if x < f64::from(bounds.left())
            || x >= f64::from(bounds.right())
            || y < f64::from(bounds.top())
            || y >= f64::from(bounds.bottom())
        {
            return;
        }
        if x < f64::from(bounds.left() + self.left_width(bounds)) {
            self.tree_offset = self
                .tree_offset
                .saturating_add_signed(rows)
                .min(self.tree_rows().len().saturating_sub(1));
        } else {
            self.table_offset = self
                .table_offset
                .saturating_add_signed(rows)
                .min(self.filtered_rows().len().saturating_sub(1));
        }
    }

    /// Draws the tree, filtering toolbar, and key/value table in `bounds`.
    pub(crate) fn draw(
        &mut self,
        frame: &mut Pixmap,
        scale: f64,
        dark: bool,
        bounds: Rect,
        cursor: Option<(f64, f64)>,
        font: Option<&FontVec>,
    ) {
        self.bounds = Some(bounds);
        let scale = scale as f32;
        let transform = Transform::from_scale(scale, scale);
        let palette = toolbar::palette(dark);
        let background = palette.panel;
        let separator = if dark {
            toolbar::rgba(255, 255, 255, 24)
        } else {
            toolbar::rgba(15, 23, 42, 28)
        };
        let left_width = self.left_width(bounds);
        let split = bounds.left() + left_width;
        toolbar::fill(
            frame,
            &PathBuilder::from_rect(bounds),
            background,
            transform,
        );
        if let Some(rule) = Rect::from_xywh(split, bounds.top(), 1.0, bounds.height()) {
            toolbar::fill(frame, &PathBuilder::from_rect(rule), separator, transform);
        }
        self.draw_tree(
            frame, scale, dark, bounds, cursor, font, &palette, separator, transform,
        );
        self.draw_table(
            frame, scale, bounds, cursor, font, &palette, separator, transform,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_tree(
        &mut self,
        frame: &mut Pixmap,
        scale: f32,
        dark: bool,
        bounds: Rect,
        cursor: Option<(f64, f64)>,
        font: Option<&FontVec>,
        palette: &toolbar::Palette,
        separator: Color,
        transform: Transform,
    ) {
        let Some(font) = font else { return };
        let rows = self.tree_rows();
        self.visible_tree.clear();
        self.visible_tree
            .extend(rows.iter().skip(self.tree_offset).cloned());
        let pane_right = bounds.left() + self.left_width(bounds);
        let top = bounds.top() + TOOLBAR_HEIGHT;
        for (visible_index, item) in self.visible_tree.iter().enumerate() {
            let row_top = top + visible_index as f32 * TREE_ROW_HEIGHT;
            if row_top + TREE_ROW_HEIGHT > bounds.bottom() - TREE_FOOTER_HEIGHT {
                break;
            }
            let selected = item.category == self.category && item.origin == self.origin;
            let hovered = cursor.is_some_and(|(x, y)| {
                x >= f64::from(bounds.left())
                    && x < f64::from(pane_right)
                    && y >= f64::from(row_top)
                    && y < f64::from(row_top + TREE_ROW_HEIGHT)
            });
            let color = if selected {
                toolbar::rgba(0x0e, 0x80, 0xd0, if dark { 100 } else { 46 })
            } else if hovered {
                palette.hover
            } else {
                background_color(dark)
            };
            if let Some(rect) = Rect::from_xywh(
                bounds.left(),
                row_top,
                pane_right - bounds.left(),
                TREE_ROW_HEIGHT,
            ) {
                toolbar::fill(frame, &PathBuilder::from_rect(rect), color, transform);
            }
            let indent = 12.0 + item.depth as f32 * 17.0;
            if item.origin.is_none() {
                draw_disclosure(
                    frame,
                    bounds.left() + indent,
                    row_top + 9.0,
                    self.expanded[item.category.index()],
                    palette.text_muted,
                    transform,
                );
            } else {
                draw_storage_glyph(
                    frame,
                    bounds.left() + indent + 2.0,
                    row_top + 7.0,
                    palette.accent,
                    transform,
                );
            }
            let unavailable = item.origin.is_none()
                && self
                    .section(item.category)
                    .map_or(!item.category.initially_available(), |section| {
                        matches!(section.state, StorageState::Unavailable(_))
                    });
            let label = match &item.origin {
                Some(origin) => origin.clone(),
                None if unavailable => format!("{}{UNAVAILABLE_SUFFIX}", item.category.label()),
                None => item.category.label().to_owned(),
            };
            let text_left =
                bounds.left() + indent + if item.origin.is_some() { 23.0 } else { 15.0 };
            let text_color = if item.origin.is_none() && !unavailable {
                palette.text
            } else {
                palette.text_muted
            };
            toolbar::draw_text(
                frame,
                font,
                TEXT_SIZE * scale,
                text_left * scale,
                (row_top + 19.0) * scale,
                (pane_right - 8.0) * scale,
                text_color,
                &label,
            );
        }
        let footer = format!("{} categories", StorageCategory::ALL.len());
        toolbar::draw_text(
            frame,
            font,
            10.5 * scale,
            (bounds.left() + 12.0) * scale,
            (bounds.bottom() - 9.0) * scale,
            (pane_right - 8.0) * scale,
            palette.text_muted,
            &footer,
        );
        if let Some(rule) = Rect::from_xywh(
            bounds.left(),
            bounds.bottom() - TREE_FOOTER_HEIGHT,
            pane_right - bounds.left(),
            1.0,
        ) {
            toolbar::fill(frame, &PathBuilder::from_rect(rule), separator, transform);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_table(
        &mut self,
        frame: &mut Pixmap,
        scale: f32,
        bounds: Rect,
        cursor: Option<(f64, f64)>,
        font: Option<&FontVec>,
        palette: &toolbar::Palette,
        separator: Color,
        transform: Transform,
    ) {
        let content = self.content_rect(bounds);
        let left = content.left();
        self.draw_toolbar(
            frame, scale, content, cursor, font, palette, separator, transform,
        );
        let table_top = bounds.top() + TOOLBAR_HEIGHT;
        if let Some(rect) = Rect::from_xywh(left, table_top, bounds.right() - left, TABLE_HEADING) {
            toolbar::fill(
                frame,
                &PathBuilder::from_rect(rect),
                palette.frame_top,
                transform,
            );
        }
        draw_rule(
            frame,
            left,
            bounds.right(),
            table_top + TABLE_HEADING,
            separator,
            transform,
        );
        if let Some(font) = font {
            for (index, (label, start, end)) in self.table_columns(content).into_iter().enumerate()
            {
                draw_label(
                    frame,
                    font,
                    scale,
                    start + 10.0,
                    table_top + 18.0,
                    end - 4.0,
                    palette.text_muted,
                    label,
                );
                if index > 0
                    && let Some(rule) =
                        Rect::from_xywh(start, table_top, 1.0, bounds.bottom() - table_top)
                {
                    toolbar::fill(frame, &PathBuilder::from_rect(rule), separator, transform);
                }
            }
        }
        let state = self.current_state();
        match state {
            StorageState::Unavailable(message) | StorageState::Error(message) => {
                self.draw_center_message(frame, scale, bounds, font, palette, &message);
            }
            StorageState::Available => {
                let rows = self.filtered_rows();
                self.visible_table.clear();
                self.visible_table
                    .extend(rows.iter().skip(self.table_offset).cloned());
                if rows.is_empty() {
                    self.draw_center_message(frame, scale, bounds, font, palette, EMPTY_MESSAGE);
                } else {
                    self.draw_rows(
                        frame, scale, bounds, cursor, font, palette, separator, transform, &rows,
                    );
                }
            }
        }
        self.draw_editor(frame, scale, content, font, palette, separator, transform);
    }

    /// Draws the inline key/value editor along the bottom of the table.
    #[allow(clippy::too_many_arguments)]
    fn draw_editor(
        &self,
        frame: &mut Pixmap,
        scale: f32,
        content: Rect,
        font: Option<&FontVec>,
        palette: &toolbar::Palette,
        separator: Color,
        transform: Transform,
    ) {
        let (Some(editor), Some(rects)) = (&self.editor, self.editor_rects(content)) else {
            return;
        };
        toolbar::fill(
            frame,
            &PathBuilder::from_rect(rects.bar),
            palette.frame_top,
            transform,
        );
        draw_rule(
            frame,
            rects.bar.left(),
            rects.bar.right(),
            rects.bar.top(),
            separator,
            transform,
        );
        let fields = [
            (rects.key, &editor.key, editor.field == EditorField::Key),
            (
                rects.value,
                &editor.value,
                editor.field == EditorField::Value,
            ),
        ];
        for (rect, _, focused) in fields {
            if let Some(path) =
                toolbar::rounded_rect(rect.x(), rect.y(), rect.width(), rect.height(), 4.0)
            {
                let fill = if focused {
                    palette.field_hover
                } else {
                    palette.field
                };
                toolbar::fill(frame, &path, fill, transform);
                let border = if focused {
                    palette.accent
                } else {
                    palette.field_border
                };
                toolbar::stroke(frame, &path, border, 1.0, transform);
            }
        }
        let Some(font) = font else { return };
        let baseline = rects.bar.top() + 24.0;
        let title = if matches!(editor.intent, StorageActionIntent::Add { .. }) {
            "Add"
        } else {
            "Edit"
        };
        draw_label(
            frame,
            font,
            scale,
            rects.bar.left() + 10.0,
            baseline,
            rects.key.left() - 4.0,
            palette.text,
            title,
        );
        for (rect, text, focused) in fields {
            let placeholder = if rect == rects.key { "Key" } else { "Value" };
            let shown = fit_tail(font, scale, text, rect.width() - 16.0);
            draw_label(
                frame,
                font,
                scale,
                rect.left() + 8.0,
                baseline,
                rect.right() - 6.0,
                if text.is_empty() {
                    palette.text_muted
                } else {
                    palette.text
                },
                if text.is_empty() { placeholder } else { shown },
            );
            if focused {
                let advance = if text.is_empty() {
                    0.0
                } else {
                    toolbar::text_advance(font, TEXT_SIZE * scale, shown) / scale
                };
                draw_caret(
                    frame,
                    rect.left() + 8.0 + advance,
                    rect.top() + 6.0,
                    rect.height() - 12.0,
                    palette.text,
                    transform,
                );
            }
        }
        let hint = "Enter saves · Esc cancels · Tab switches";
        let hint_left = rects.value.right() + 12.0;
        let hint_width = toolbar::text_advance(font, 11.0 * scale, hint) / scale;
        if hint_left + hint_width < rects.bar.right() - 8.0 {
            toolbar::draw_text(
                frame,
                font,
                11.0 * scale,
                hint_left * scale,
                baseline * scale,
                (rects.bar.right() - 8.0) * scale,
                palette.text_muted,
                hint,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_toolbar(
        &self,
        frame: &mut Pixmap,
        scale: f32,
        content: Rect,
        cursor: Option<(f64, f64)>,
        font: Option<&FontVec>,
        palette: &toolbar::Palette,
        separator: Color,
        transform: Transform,
    ) {
        if let Some(rect) = Rect::from_xywh(
            content.left(),
            content.top(),
            content.width(),
            TOOLBAR_HEIGHT,
        ) {
            toolbar::fill(
                frame,
                &PathBuilder::from_rect(rect),
                palette.panel,
                transform,
            );
        }
        draw_rule(
            frame,
            content.left(),
            content.right(),
            content.top() + TOOLBAR_HEIGHT,
            separator,
            transform,
        );
        let buttons = self.button_rects(content);
        let filter_color = if self.filter_focused {
            palette.field_hover
        } else {
            palette.field
        };
        if let Some(path) = toolbar::rounded_rect(
            buttons.filter.x(),
            buttons.filter.y(),
            buttons.filter.width(),
            buttons.filter.height(),
            4.0,
        ) {
            toolbar::fill(frame, &path, filter_color, transform);
            toolbar::stroke(frame, &path, palette.field_border, 1.0, transform);
        }
        if let Some(font) = font {
            let placeholder = if self.filter.is_empty() {
                "Filter items"
            } else {
                &self.filter
            };
            draw_label(
                frame,
                font,
                scale,
                buttons.filter.left() + 9.0,
                buttons.filter.top() + 19.0,
                buttons.filter.right() - 6.0,
                if self.filter.is_empty() {
                    palette.text_muted
                } else {
                    palette.text
                },
                placeholder,
            );
            if self.filter_focused {
                let advance = if self.filter.is_empty() {
                    0.0
                } else {
                    toolbar::text_advance(font, TEXT_SIZE * scale, &self.filter) / scale
                };
                draw_caret(
                    frame,
                    (buttons.filter.left() + 9.0 + advance).min(buttons.filter.right() - 6.0),
                    buttons.filter.top() + 7.0,
                    buttons.filter.height() - 14.0,
                    palette.text,
                    transform,
                );
            }
        }
        self.draw_icon_button(
            frame,
            scale,
            buttons.add,
            cursor,
            palette,
            transform,
            Icon::Add,
        );
        self.draw_icon_button(
            frame,
            scale,
            buttons.delete,
            cursor,
            palette,
            transform,
            Icon::Delete,
        );
        self.draw_icon_button(
            frame,
            scale,
            buttons.refresh,
            cursor,
            palette,
            transform,
            Icon::Refresh,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_rows(
        &self,
        frame: &mut Pixmap,
        scale: f32,
        bounds: Rect,
        cursor: Option<(f64, f64)>,
        font: Option<&FontVec>,
        palette: &toolbar::Palette,
        separator: Color,
        transform: Transform,
        rows: &[StorageRow],
    ) {
        let Some(font) = font else { return };
        let left = bounds.left() + self.left_width(bounds);
        let columns = self.table_columns(
            Rect::from_ltrb(left, bounds.top(), bounds.right(), bounds.bottom()).unwrap(),
        );
        let table_start = bounds.top() + TOOLBAR_HEIGHT + TABLE_HEADING;
        let usable = (bounds.bottom() - table_start).max(0.0);
        let row_count = (usable / ROW_HEIGHT).ceil() as usize;
        for visible_index in 0..row_count {
            let index = self.table_offset + visible_index;
            let Some(row) = rows.get(index) else { break };
            let row_top = table_start + visible_index as f32 * ROW_HEIGHT;
            let hovered = cursor.is_some_and(|(x, y)| {
                x >= f64::from(left)
                    && x < f64::from(bounds.right())
                    && y >= f64::from(row_top)
                    && y < f64::from(row_top + ROW_HEIGHT)
            });
            let selected = self.selected_key.as_ref() == Some(&row.key);
            if let Some(rect) = Rect::from_xywh(left, row_top, bounds.right() - left, ROW_HEIGHT) {
                if hovered || selected {
                    toolbar::fill(
                        frame,
                        &PathBuilder::from_rect(rect),
                        if selected {
                            palette.selection
                        } else {
                            palette.hover
                        },
                        transform,
                    );
                } else if visible_index % 2 == 1 {
                    toolbar::fill(
                        frame,
                        &PathBuilder::from_rect(rect),
                        palette.frame_bottom,
                        transform,
                    );
                }
            }
            let values = std::iter::once(row.key.as_str())
                .chain(std::iter::once(row.value.as_str()))
                .chain(row.extra.iter().map(String::as_str));
            for ((_, start, end), value) in columns.iter().zip(values) {
                draw_label(
                    frame,
                    font,
                    scale,
                    start + 10.0,
                    row_top + 17.0,
                    end - 4.0,
                    palette.text,
                    value,
                );
            }
            draw_rule(
                frame,
                left,
                bounds.right(),
                row_top + ROW_HEIGHT - 1.0,
                separator,
                transform,
            );
        }
    }

    fn draw_center_message(
        &self,
        frame: &mut Pixmap,
        scale: f32,
        bounds: Rect,
        font: Option<&FontVec>,
        palette: &toolbar::Palette,
        message: &str,
    ) {
        let Some(font) = font else { return };
        let table_left = bounds.left() + self.left_width(bounds);
        let center_x = table_left + (bounds.right() - table_left) / 2.0;
        let center_y =
            bounds.top() + TOOLBAR_HEIGHT + (bounds.bottom() - bounds.top() - TOOLBAR_HEIGHT) / 2.0;
        let width = toolbar::text_advance(font, TEXT_SIZE * scale, message);
        toolbar::draw_text(
            frame,
            font,
            TEXT_SIZE * scale,
            center_x * scale - width / 2.0,
            center_y * scale,
            bounds.right() * scale - 8.0,
            palette.text_muted,
            message,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_icon_button(
        &self,
        frame: &mut Pixmap,
        scale: f32,
        rect: Rect,
        cursor: Option<(f64, f64)>,
        palette: &toolbar::Palette,
        transform: Transform,
        icon: Icon,
    ) {
        if cursor.is_some_and(|(x, y)| contains(rect, x, y))
            && let Some(path) =
                toolbar::rounded_rect(rect.x(), rect.y(), rect.width(), rect.height(), 4.0)
        {
            toolbar::fill(frame, &path, palette.hover, transform);
        }
        let x = rect.left() + rect.width() / 2.0;
        let y = rect.top() + rect.height() / 2.0;
        let color = palette.icon;
        match icon {
            Icon::Add => {
                stroke_line(frame, (x - 5.0, y), (x + 5.0, y), color, scale);
                stroke_line(frame, (x, y - 5.0), (x, y + 5.0), color, scale);
            }
            Icon::Delete => {
                if let Some(path) = toolbar::rounded_rect(x - 4.5, y - 4.0, 9.0, 10.0, 1.5) {
                    toolbar::stroke(frame, &path, color, 1.3, transform);
                }
                stroke_line(frame, (x - 6.0, y - 6.0), (x + 6.0, y - 6.0), color, scale);
                stroke_line(frame, (x - 2.0, y - 8.0), (x + 2.0, y - 8.0), color, scale);
            }
            Icon::Refresh => {
                draw_refresh(frame, x, y, color, transform, scale);
            }
        }
    }

    fn button_rects(&self, content: Rect) -> ButtonRects {
        let button_size = 28.0;
        let right = content.right() - 8.0;
        let refresh = Rect::from_xywh(
            right - button_size,
            content.top() + 5.0,
            button_size,
            button_size,
        )
        .unwrap();
        let delete = Rect::from_xywh(
            refresh.left() - button_size - 5.0,
            refresh.top(),
            button_size,
            button_size,
        )
        .unwrap();
        let add = Rect::from_xywh(
            delete.left() - button_size - 5.0,
            refresh.top(),
            button_size,
            button_size,
        )
        .unwrap();
        let filter_right = (add.left() - 9.0).max(content.left() + 110.0);
        let filter_width = (filter_right - content.left() - 12.0).clamp(80.0, FILTER_WIDTH);
        let filter = Rect::from_xywh(
            content.left() + 10.0,
            content.top() + 5.0,
            filter_width,
            button_size,
        )
        .unwrap();
        ButtonRects {
            filter,
            add,
            delete,
            refresh,
        }
    }

    /// The table side of the panel: everything right of the tree.
    fn content_rect(&self, bounds: Rect) -> Rect {
        let left = (bounds.left() + self.left_width(bounds)).min(bounds.right() - 1.0);
        Rect::from_ltrb(left, bounds.top(), bounds.right(), bounds.bottom())
            .expect("storage pane has positive size")
    }

    /// Editor bar and field areas when the editor is open and fits.
    fn editor_rects(&self, content: Rect) -> Option<EditorRects> {
        self.editor.as_ref()?;
        let bar = Rect::from_xywh(
            content.left(),
            content.bottom() - EDITOR_HEIGHT,
            content.width(),
            EDITOR_HEIGHT,
        )?;
        let fields_left = bar.left() + 48.0;
        let available = (bar.right() - 10.0 - fields_left).max(80.0);
        let key_width = (available * 0.3).clamp(60.0, 200.0);
        let value_width = (available - key_width - 8.0).clamp(40.0, 420.0);
        let key = Rect::from_xywh(
            fields_left,
            bar.top() + 6.0,
            key_width,
            EDITOR_HEIGHT - 12.0,
        )?;
        let value = Rect::from_xywh(
            key.right() + 8.0,
            key.top(),
            value_width,
            EDITOR_HEIGHT - 12.0,
        )?;
        Some(EditorRects { bar, key, value })
    }

    fn table_columns(&self, content: Rect) -> Vec<(&'static str, f32, f32)> {
        let labels: &[&str] = if self.category == StorageCategory::Cookies {
            &[
                "Name", "Value", "Domain", "Path", "Expires", "HttpOnly", "Secure", "SameSite",
            ]
        } else {
            &["Key", "Value"]
        };
        let weights: &[f32] = if self.category == StorageCategory::Cookies {
            &[0.15, 0.20, 0.12, 0.08, 0.17, 0.09, 0.08, 0.11]
        } else {
            &[0.34, 0.66]
        };
        let mut x = content.left();
        labels
            .iter()
            .zip(weights)
            .enumerate()
            .map(|(i, (label, weight))| {
                let start = x;
                x += content.width() * weight;
                if i + 1 == labels.len() {
                    x = content.right();
                }
                (*label, start, x)
            })
            .collect()
    }

    fn left_width(&self, bounds: Rect) -> f32 {
        (bounds.width() * 0.23)
            .clamp(LEFT_MIN, LEFT_MAX)
            .min(bounds.width() * 0.45)
    }

    fn tree_rows(&self) -> Vec<VisibleTreeRow> {
        let mut rows = Vec::new();
        for category in StorageCategory::ALL {
            rows.push(VisibleTreeRow {
                category,
                origin: None,
                depth: 0,
            });
            if self.expanded[category.index()]
                && let Some(section) = self.section(category)
            {
                rows.extend(section.origins.iter().map(|origin| VisibleTreeRow {
                    category,
                    origin: Some(origin.origin.clone()),
                    depth: 1,
                }));
            }
        }
        rows
    }

    fn section(&self, category: StorageCategory) -> Option<&StorageCategorySnapshot> {
        self.snapshot
            .categories
            .iter()
            .find(|section| section.category == category)
    }

    fn origin_snapshot(
        &self,
        category: &StorageCategory,
        origin: &str,
    ) -> Option<&StorageOriginSnapshot> {
        self.section(*category)?
            .origins
            .iter()
            .find(|item| item.origin == origin)
    }

    fn current_state(&self) -> StorageState {
        if let Some(origin) = &self.origin
            && let Some(snapshot) = self.origin_snapshot(&self.category, origin)
        {
            return snapshot.state.clone();
        }
        self.section(self.category).map_or_else(
            || {
                if self.category.initially_available() {
                    StorageState::Available
                } else {
                    StorageState::Unavailable("This storage type is not available yet".to_owned())
                }
            },
            |section| section.state.clone(),
        )
    }

    fn current_rows(&self) -> Vec<StorageRow> {
        let rows = if let Some(origin) = &self.origin {
            self.origin_snapshot(&self.category, origin)
                .map(|snapshot| snapshot.rows.as_slice())
                .unwrap_or(&[])
        } else {
            &[]
        };
        rows.iter()
            .filter(|row| {
                self.filter.is_empty()
                    || row.key.to_lowercase().contains(&self.filter.to_lowercase())
                    || row
                        .value
                        .to_lowercase()
                        .contains(&self.filter.to_lowercase())
                    || row
                        .extra
                        .iter()
                        .any(|value| value.to_lowercase().contains(&self.filter.to_lowercase()))
            })
            .cloned()
            .collect()
    }

    fn filtered_rows(&self) -> Vec<StorageRow> {
        self.current_rows()
    }
}

impl StorageCategory {
    const fn index(self) -> usize {
        match self {
            Self::CacheStorage => 0,
            Self::Cookies => 1,
            Self::IndexedDb => 2,
            Self::LocalStorage => 3,
            Self::SessionStorage => 4,
        }
    }
}

#[derive(Clone, Copy)]
struct ButtonRects {
    filter: Rect,
    add: Rect,
    delete: Rect,
    refresh: Rect,
}

#[derive(Clone, Copy)]
enum Icon {
    Add,
    Delete,
    Refresh,
}

fn background_color(dark: bool) -> Color {
    toolbar::palette(dark).panel
}

#[allow(clippy::too_many_arguments)]
fn draw_label(
    frame: &mut Pixmap,
    font: &FontVec,
    scale: f32,
    x: f32,
    baseline: f32,
    clip: f32,
    color: Color,
    text: &str,
) {
    // `draw_text` outlines every glyph, even past the clip, and storage
    // values can be megabytes long; no cell is wide enough for more.
    let text = text
        .char_indices()
        .nth(MAX_DRAWN_CHARS)
        .map_or(text, |(end, _)| &text[..end]);
    toolbar::draw_text(
        frame,
        font,
        TEXT_SIZE * scale,
        x * scale,
        baseline * scale,
        clip * scale,
        color,
        text,
    );
}

fn draw_rule(
    frame: &mut Pixmap,
    left: f32,
    right: f32,
    y: f32,
    color: Color,
    transform: Transform,
) {
    if let Some(rect) = Rect::from_xywh(left, y, right - left, 1.0) {
        toolbar::fill(frame, &PathBuilder::from_rect(rect), color, transform);
    }
}

fn draw_disclosure(
    frame: &mut Pixmap,
    x: f32,
    y: f32,
    expanded: bool,
    color: Color,
    transform: Transform,
) {
    let mut path = PathBuilder::new();
    if expanded {
        path.move_to(x, y);
        path.line_to(x + 10.0, y);
        path.line_to(x + 5.0, y + 7.0);
    } else {
        path.move_to(x, y);
        path.line_to(x + 7.0, y + 5.0);
        path.line_to(x, y + 10.0);
    }
    path.close();
    if let Some(path) = path.finish() {
        toolbar::fill(frame, &path, color, transform);
    }
}

fn draw_storage_glyph(frame: &mut Pixmap, x: f32, y: f32, color: Color, transform: Transform) {
    if let Some(path) = toolbar::rounded_rect(x, y, 15.0, 15.0, 7.5) {
        toolbar::stroke(frame, &path, color, 1.2, transform);
    }
    if let Some(rect) = Rect::from_xywh(x + 6.0, y + 4.0, 3.0, 3.0) {
        toolbar::fill(frame, &PathBuilder::from_rect(rect), color, transform);
    }
}

fn stroke_line(frame: &mut Pixmap, from: (f32, f32), to: (f32, f32), color: Color, scale: f32) {
    let mut builder = PathBuilder::new();
    builder.move_to(from.0, from.1);
    builder.line_to(to.0, to.1);
    if let Some(path) = builder.finish() {
        toolbar::stroke(
            frame,
            &path,
            color,
            1.4,
            Transform::from_scale(scale, scale),
        );
    }
}

fn draw_refresh(
    frame: &mut Pixmap,
    x: f32,
    y: f32,
    color: Color,
    transform: Transform,
    scale: f32,
) {
    let mut path = PathBuilder::new();
    path.move_to(x + 5.0, y - 4.0);
    path.cubic_to(x + 1.0, y - 8.0, x - 6.5, y - 5.5, x - 6.5, y + 0.5);
    path.cubic_to(x - 6.5, y + 5.5, x - 1.0, y + 7.0, x + 4.0, y + 4.0);
    if let Some(path) = path.finish() {
        toolbar::stroke(frame, &path, color, 1.4, transform);
    }
    let mut arrow = PathBuilder::new();
    arrow.move_to(x + 2.0, y - 7.0);
    arrow.line_to(x + 7.0, y - 5.5);
    arrow.line_to(x + 5.5, y - 1.0);
    arrow.close();
    if let Some(path) = arrow.finish() {
        toolbar::fill(frame, &path, color, transform);
    }
    let _ = scale;
}

/// Draws a one-pixel text caret at `x`, `height` tall from `top`.
fn draw_caret(
    frame: &mut Pixmap,
    x: f32,
    top: f32,
    height: f32,
    color: Color,
    transform: Transform,
) {
    if let Some(rect) = Rect::from_xywh(x, top, 1.0, height) {
        toolbar::fill(frame, &PathBuilder::from_rect(rect), color, transform);
    }
}

/// The longest suffix of `text` that fits in `width` logical pixels, so the
/// end being typed stays visible in a narrow field. Measures one character
/// at a time from the end (ignoring kerning) so long values stay cheap.
fn fit_tail<'a>(font: &FontVec, scale: f32, text: &'a str, width: f32) -> &'a str {
    let size = TEXT_SIZE * scale;
    let mut used = 0.0;
    let mut buffer = [0; 4];
    for (index, character) in text.char_indices().rev() {
        used += toolbar::text_advance(font, size, character.encode_utf8(&mut buffer)) / scale;
        if used > width {
            return &text[index + character.len_utf8()..];
        }
    }
    text
}

fn contains(rect: Rect, x: f64, y: f64) -> bool {
    x >= f64::from(rect.left())
        && x < f64::from(rect.right())
        && y >= f64::from(rect.top())
        && y < f64::from(rect.bottom())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_snapshot() -> StorageSnapshot {
        StorageSnapshot {
            categories: vec![StorageCategorySnapshot {
                category: StorageCategory::LocalStorage,
                state: StorageState::Available,
                origins: vec![StorageOriginSnapshot {
                    origin: "https://example.test".into(),
                    state: StorageState::Available,
                    rows: vec![StorageRow {
                        key: "theme".into(),
                        value: "dark".into(),
                        extra: Vec::new(),
                    }],
                }],
            }],
        }
    }

    #[test]
    fn unsupported_categories_are_unavailable() {
        let panel = StoragePanel::default();
        assert!(matches!(panel.current_state(), StorageState::Available));
        let snapshot = StorageSnapshot::default();
        assert!(matches!(
            snapshot.categories[StorageCategory::IndexedDb.index()].state,
            StorageState::Unavailable(_)
        ));
        assert!(matches!(
            snapshot.categories[StorageCategory::CacheStorage.index()].state,
            StorageState::Unavailable(_)
        ));
    }

    const ORIGIN: &str = "https://example.test";

    fn key(text: &str) -> Key<&str> {
        Key::Character(text)
    }

    fn named(key: NamedKey) -> Key<&'static str> {
        Key::Named(key)
    }

    /// A panel showing the sample origin, laid out as if drawn in 800×300.
    fn laid_out_panel() -> StoragePanel {
        let mut panel = StoragePanel::new(sample_snapshot());
        panel.select(StorageCategory::LocalStorage, Some(ORIGIN));
        panel.bounds = Rect::from_xywh(0.0, 0.0, 800.0, 300.0);
        panel
    }

    #[test]
    fn tree_rows_stop_above_the_footer_and_footer_clicks_are_ignored() {
        let mut panel = laid_out_panel();
        // Room for exactly one tree row between the toolbar and the footer.
        let height = TOOLBAR_HEIGHT + TREE_ROW_HEIGHT + TREE_FOOTER_HEIGHT;
        panel.bounds = Rect::from_xywh(0.0, 0.0, 800.0, height);
        let before = (panel.category, panel.origin.clone());

        // The second tree row would start here, under the footer.
        let footer_y = f64::from(TOOLBAR_HEIGHT + TREE_ROW_HEIGHT + 4.0);
        assert_eq!(
            panel.click(Some((10.0, footer_y)), false),
            StorageClick::Ignored
        );
        assert_eq!((panel.category, panel.origin.clone()), before);

        // The first row, fully above the footer, still responds.
        let first_row_y = f64::from(TOOLBAR_HEIGHT + 4.0);
        assert_eq!(
            panel.click(Some((10.0, first_row_y)), false),
            StorageClick::Changed
        );
    }

    fn type_text(panel: &mut StoragePanel, text: &str) {
        for character in text.chars() {
            let text = character.to_string();
            let key = if character == ' ' {
                named(NamedKey::Space)
            } else {
                Key::Character(text.as_str())
            };
            assert_eq!(panel.key(&key), StorageKeyResult::Handled);
        }
    }

    #[test]
    fn add_editor_collects_key_and_value_and_returns_intent_on_enter() {
        let mut panel = laid_out_panel();
        assert!(panel.begin_add());
        assert!(panel.editing());
        type_text(&mut panel, "lang");
        assert_eq!(panel.key(&named(NamedKey::Tab)), StorageKeyResult::Handled);
        type_text(&mut panel, "en US");
        assert_eq!(
            panel.key(&named(NamedKey::Backspace)),
            StorageKeyResult::Handled
        );
        assert_eq!(
            panel.key(&named(NamedKey::Enter)),
            StorageKeyResult::Action(
                StorageActionIntent::Add {
                    category: StorageCategory::LocalStorage,
                    origin: ORIGIN.into(),
                },
                Some(StorageEdit {
                    key: "lang".into(),
                    value: "en U".into(),
                }),
            )
        );
        assert!(!panel.editing());
        assert!(panel.has_focus(), "the table keeps focus after saving");
    }

    #[test]
    fn editor_rejects_an_empty_key_and_escape_cancels_without_an_intent() {
        let mut panel = laid_out_panel();
        assert!(panel.begin_add());
        assert_eq!(
            panel.key(&named(NamedKey::Enter)),
            StorageKeyResult::Handled
        );
        assert!(panel.editing(), "an empty key keeps the form open");
        type_text(&mut panel, "k");
        assert_eq!(
            panel.key(&named(NamedKey::Escape)),
            StorageKeyResult::Handled
        );
        assert!(!panel.editing());
        // Escape again is not the editor's: the shell may close the dock.
        assert_eq!(
            panel.key(&named(NamedKey::Escape)),
            StorageKeyResult::Ignored
        );
    }

    #[test]
    fn add_needs_a_readable_origin() {
        let mut panel = StoragePanel::new(sample_snapshot());
        assert!(!panel.begin_add(), "no origin selected");
        panel.select(StorageCategory::IndexedDb, Some(ORIGIN));
        assert!(!panel.begin_add(), "IndexedDB is unavailable");
    }

    #[test]
    fn double_click_on_a_row_edits_it_and_enter_returns_the_edit_intent() {
        let mut panel = laid_out_panel();
        let row = panel.row_center(0);
        assert_eq!(panel.click(row, false), StorageClick::Changed);
        assert!(!panel.editing());
        assert_eq!(panel.click(row, true), StorageClick::Changed);
        assert!(panel.editing());
        for _ in 0.."dark".len() {
            panel.key(&named(NamedKey::Backspace));
        }
        type_text(&mut panel, "light");
        assert_eq!(
            panel.key(&named(NamedKey::Enter)),
            StorageKeyResult::Action(
                StorageActionIntent::Edit {
                    category: StorageCategory::LocalStorage,
                    origin: ORIGIN.into(),
                    row: StorageRow::new("theme", "dark"),
                },
                Some(StorageEdit {
                    key: "theme".into(),
                    value: "light".into(),
                }),
            )
        );
    }

    #[test]
    fn enter_on_the_focused_table_edits_and_a_click_elsewhere_cancels() {
        let mut panel = laid_out_panel();
        panel.click(panel.row_center(0), false);
        assert_eq!(
            panel.key(&named(NamedKey::Enter)),
            StorageKeyResult::Handled
        );
        assert!(panel.editing());
        assert_eq!(
            panel.click(Some((5.0, 100.0)), false),
            StorageClick::Changed
        );
        assert!(!panel.editing(), "a tree click cancels the editor");
        panel.begin_add();
        assert_eq!(
            panel.click(Some((900.0, 10.0)), false),
            StorageClick::Ignored
        );
        assert!(!panel.editing() && !panel.has_focus());
    }

    #[test]
    fn focused_filter_takes_typing_and_escape_returns_keys_to_the_shell() {
        let mut panel = laid_out_panel();
        assert_eq!(
            panel.click(panel.filter_center(), false),
            StorageClick::FocusFilter
        );
        assert!(panel.filter_focused());
        assert!(panel.captures_key(&key("x")));
        type_text(&mut panel, "th x");
        assert_eq!(
            panel.key(&named(NamedKey::Backspace)),
            StorageKeyResult::Handled
        );
        assert_eq!(panel.filter(), "th ");
        // Arrows and other named keys are swallowed, not sent to the page.
        assert_eq!(
            panel.key(&named(NamedKey::ArrowLeft)),
            StorageKeyResult::Handled
        );
        // Backspace edits the filter; it never deletes a row.
        panel.selected_key = Some("theme".into());
        assert_eq!(
            panel.key(&named(NamedKey::Backspace)),
            StorageKeyResult::Handled
        );
        assert_eq!(panel.filter(), "th");
        assert_eq!(
            panel.key(&named(NamedKey::Escape)),
            StorageKeyResult::Handled
        );
        assert!(!panel.filter_focused());
        assert_eq!(panel.filter(), "th", "Escape keeps the query");
        assert!(!panel.captures_key(&key("y")));
        assert_eq!(panel.key(&key("y")), StorageKeyResult::Ignored);
        assert_eq!(panel.filter(), "th");
    }

    #[test]
    fn delete_and_backspace_on_the_focused_table_delete_the_selected_row() {
        let mut panel = laid_out_panel();
        assert_eq!(
            panel.key(&named(NamedKey::Delete)),
            StorageKeyResult::Ignored
        );
        panel.click(panel.row_center(0), false);
        let delete = StorageKeyResult::Action(
            StorageActionIntent::Delete {
                category: StorageCategory::LocalStorage,
                origin: ORIGIN.into(),
                key: "theme".into(),
            },
            None,
        );
        assert_eq!(panel.key(&named(NamedKey::Delete)), delete);
        assert_eq!(panel.key(&named(NamedKey::Backspace)), delete);
        // Without a selected row the table leaves Delete to the shell.
        panel.click(panel.row_center(3), false);
        assert!(!panel.captures_key(&named(NamedKey::Delete)));
        assert_eq!(
            panel.key(&named(NamedKey::Backspace)),
            StorageKeyResult::Ignored
        );
    }

    #[test]
    fn arrow_keys_move_the_selection_and_a_refresh_drops_a_vanished_row() {
        let mut snapshot = sample_snapshot();
        snapshot.categories[0].origins[0]
            .rows
            .push(StorageRow::new("zoom", "2"));
        let mut panel = laid_out_panel();
        panel.set_snapshot(snapshot);
        panel.select_row("theme");
        panel.key(&named(NamedKey::ArrowDown));
        assert_eq!(panel.selected_key.as_deref(), Some("zoom"));
        panel.key(&named(NamedKey::ArrowUp));
        assert_eq!(panel.selected_key.as_deref(), Some("theme"));
        panel.set_snapshot(sample_snapshot());
        assert_eq!(panel.selected_key.as_deref(), Some("theme"));
        panel.select_row("zoom");
        panel.set_snapshot(sample_snapshot());
        assert_eq!(panel.selected_key, None);
    }

    #[test]
    fn clear_without_a_selected_row_targets_the_origin_then_the_category() {
        let mut panel = laid_out_panel();
        assert_eq!(
            panel.clear_or_delete_intent(),
            Some(StorageActionIntent::Clear(StorageClearScope::Origin {
                category: StorageCategory::LocalStorage,
                origin: ORIGIN.into(),
            }))
        );
        panel.select(StorageCategory::Cookies, None);
        assert_eq!(
            panel.clear_or_delete_intent(),
            Some(StorageActionIntent::Clear(StorageClearScope::Category(
                StorageCategory::Cookies
            )))
        );
    }

    #[test]
    fn panel_draws_tree_table_filter_and_editor_at_each_scale() {
        let font = crate::page_source::load_font();
        for scale in [1.0, 2.0] {
            let mut panel = laid_out_panel();
            let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 300.0).unwrap();
            let mut frame = Pixmap::new(1600, 600).unwrap();
            panel.focus_filter();
            panel.append_filter_text("the");
            panel.draw(&mut frame, scale, false, bounds, None, font.as_ref());
            panel.select_row("theme");
            assert!(panel.begin_edit_selected());
            panel.key(&Key::Character(&"x".repeat(400)));
            let before = frame.clone();
            panel.draw(&mut frame, scale, true, bounds, None, font.as_ref());
            assert_ne!(frame.data(), before.data(), "the editor bar is painted");
            // A dock squeezed to almost nothing still draws without panicking.
            let tiny = Rect::from_xywh(0.0, 0.0, 40.0, 20.0).unwrap();
            panel.draw(&mut frame, scale, false, tiny, None, font.as_ref());
        }
    }

    #[test]
    fn filtering_and_edit_intent_follow_selected_origin_row() {
        let mut panel = StoragePanel::new(sample_snapshot());
        panel.category = StorageCategory::LocalStorage;
        panel.origin = Some("https://example.test".into());
        panel.set_filter("theme".into());
        panel.selected_key = Some("theme".into());
        assert_eq!(panel.current_rows().len(), 1);
        assert_eq!(
            panel.edit_selected(),
            Some(StorageActionIntent::Edit {
                category: StorageCategory::LocalStorage,
                origin: "https://example.test".into(),
                row: StorageRow {
                    key: "theme".into(),
                    value: "dark".into(),
                    extra: Vec::new(),
                },
            })
        );
    }
}
