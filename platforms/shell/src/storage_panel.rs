//! Modular, shell-local view model and renderer for the DevTools Storage tab.
//!
//! The panel owns only presentation state. Storage backends provide snapshots
//! through [`StoragePanel::set_snapshot`] and execute the action intents
//! returned by [`StoragePanel::click`] or [`StoragePanel::edit_selected`].

use ab_glyph::FontVec;
use tiny_skia::{Color, PathBuilder, Pixmap, Rect, Transform};

use crate::toolbar;

const TOOLBAR_HEIGHT: f32 = 38.0;
const TABLE_HEADING: f32 = 26.0;
const ROW_HEIGHT: f32 = 25.0;
const TREE_ROW_HEIGHT: f32 = 29.0;
const LEFT_MIN: f32 = 180.0;
const LEFT_MAX: f32 = 280.0;
const FILTER_WIDTH: f32 = 240.0;
const EDGE: f32 = 10.0;
const TEXT_SIZE: f32 = 12.5;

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
            selected_key: None,
            tree_offset: 0,
            table_offset: 0,
            visible_tree: Vec::new(),
            visible_table: Vec::new(),
        }
    }

    /// Replaces the backend snapshot while retaining a still-valid selection.
    pub(crate) fn set_snapshot(&mut self, snapshot: StorageSnapshot) {
        self.snapshot = snapshot;
        if let Some(origin) = &self.origin
            && self.origin_snapshot(&self.category, origin).is_none()
        {
            self.origin = None;
            self.selected_key = None;
        }
        self.table_offset = 0;
    }

    /// Selected category.
    pub(crate) fn category(&self) -> StorageCategory {
        self.category
    }

    /// Selected origin, if the user selected one in the tree.
    pub(crate) fn origin(&self) -> Option<&str> {
        self.origin.as_deref()
    }

    /// Current filter text.
    pub(crate) fn filter(&self) -> &str {
        &self.filter
    }

    /// Whether keyboard text should be routed into the filter field.
    pub(crate) fn filter_focused(&self) -> bool {
        self.filter_focused
    }

    /// Replaces the filter query and resets the table to its first row.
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

    /// Returns an edit intent for the selected row, if any.
    pub(crate) fn edit_selected(&self) -> Option<StorageActionIntent> {
        let category = self.category;
        let origin = self.origin.clone()?;
        let key = self.selected_key.as_ref()?;
        let row = self
            .current_rows()
            .into_iter()
            .find(|row| &row.key == key)?;
        Some(StorageActionIntent::Edit {
            category,
            origin,
            row,
        })
    }

    /// Clears the selected row, or the selected origin/category when no row
    /// is selected. This is an intent only; the shell can confirm first.
    pub(crate) fn clear_or_delete_intent(&self) -> Option<StorageActionIntent> {
        if let (Some(origin), Some(key)) = (&self.origin, &self.selected_key) {
            return Some(StorageActionIntent::Delete {
                category: self.category,
                origin: origin.clone(),
                key: key.clone(),
            });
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
    pub(crate) fn click(&mut self, cursor: Option<(f64, f64)>, double_click: bool) -> StorageClick {
        let Some(bounds) = self.bounds else {
            return StorageClick::Ignored;
        };
        let Some((x, y)) = cursor else {
            return StorageClick::Ignored;
        };
        if x < f64::from(bounds.left())
            || x >= f64::from(bounds.right())
            || y < f64::from(bounds.top())
            || y >= f64::from(bounds.bottom())
        {
            self.filter_focused = false;
            return StorageClick::Ignored;
        }
        let left_width = self.left_width(bounds);
        let left_right = bounds.left() + left_width;
        if x < f64::from(left_right) {
            return self.click_tree(x, y, bounds);
        }
        let content = Rect::from_ltrb(left_right, bounds.top(), bounds.right(), bounds.bottom())
            .expect("storage pane has positive size");
        if contains(self.button_rects(content).filter, x, y) {
            self.filter_focused = true;
            return StorageClick::FocusFilter;
        }
        self.filter_focused = false;
        let buttons = self.button_rects(content);
        if contains(buttons.add, x, y) {
            return self.origin.clone().map_or(StorageClick::Ignored, |origin| {
                StorageClick::Action(StorageActionIntent::Add {
                    category: self.category,
                    origin,
                })
            });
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
            return StorageClick::Ignored;
        }
        let row = ((y as f32 - bounds.top() - TOOLBAR_HEIGHT - TABLE_HEADING) / ROW_HEIGHT).floor();
        if row < 0.0 {
            return StorageClick::Ignored;
        }
        let index = self.table_offset + row as usize;
        let rows = self.current_rows();
        if let Some(entry) = rows.get(index) {
            self.selected_key = Some(entry.key.clone());
            if double_click {
                return self
                    .edit_selected()
                    .map_or(StorageClick::Changed, StorageClick::Action);
            }
            StorageClick::Changed
        } else {
            self.selected_key = None;
            StorageClick::Ignored
        }
    }

    fn click_tree(&mut self, x: f64, y: f64, bounds: Rect) -> StorageClick {
        let row = ((y as f32 - bounds.top() - TOOLBAR_HEIGHT) / TREE_ROW_HEIGHT).floor();
        if row < 0.0 {
            return StorageClick::Ignored;
        }
        let index = self.tree_offset + row as usize;
        let rows = self.tree_rows();
        let Some(item) = rows.get(index).cloned() else {
            return StorageClick::Ignored;
        };
        self.filter_focused = false;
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
        let _ = x;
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
            frame, scale, bounds, cursor, font, &palette, separator, transform,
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
            if row_top + TREE_ROW_HEIGHT > bounds.bottom() {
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
            let label = item.origin.as_deref().unwrap_or(item.category.label());
            let text_left =
                bounds.left() + indent + if item.origin.is_some() { 23.0 } else { 15.0 };
            let text_color = if item.origin.is_none() {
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
                label,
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
            bounds.bottom() - 26.0,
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
        let left = bounds.left() + self.left_width(bounds);
        let content = Rect::from_ltrb(left, bounds.top(), bounds.right(), bounds.bottom())
            .expect("storage table has positive size");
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
                    self.draw_center_message(
                        frame,
                        scale,
                        bounds,
                        font,
                        palette,
                        "No data for this selection",
                    );
                    return;
                }
                self.draw_rows(
                    frame, scale, bounds, cursor, font, palette, separator, transform, &rows,
                );
            }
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
        let filter_width = (filter_right - content.left() - 12.0)
            .min(FILTER_WIDTH)
            .max(80.0);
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
            if self.expanded[category.index()] {
                if let Some(section) = self.section(category) {
                    rows.extend(section.origins.iter().map(|origin| VisibleTreeRow {
                        category,
                        origin: Some(origin.origin.clone()),
                        depth: 1,
                    }));
                }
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
        if let Some(origin) = &self.origin {
            return self
                .origin_snapshot(&self.category, origin)
                .map_or(StorageState::Available, |origin| origin.state.clone());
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
