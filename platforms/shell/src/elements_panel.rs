//! The resizable DevTools dock: a small read-only Elements tree derived from
//! loaded HTML (not the live JS DOM), the Compatibility audit from
//! [`crate::compat_panel`], the Network and Console session logs, and the
//! Performance timeline.

use std::collections::HashSet;

use ab_glyph::FontVec;
use html::{HTMLDocument, NodeID, NodeKind};
use tiny_skia::{Color, Path, PathBuilder, Pixmap, Rect, Transform};

use crate::compat_panel::CompatView;
use network_table::NetworkView;

mod network_table;
use crate::toolbar;
use devtools::network::NetworkLog;
use devtools::performance::{EventCategory, PerformanceLog};
use devtools::{Console, Level};

#[derive(Clone, Debug, PartialEq, Eq)]
struct ElementRow {
    depth: usize,
    node: NodeID,
    label: String,
    selector: String,
    has_children: bool,
    inline_style: Option<String>,
}

/// The dock's tabs, in header order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DockTab {
    Elements,
    Compatibility,
    Network,
    Performance,
    Console,
}

impl DockTab {
    const ALL: [Self; 5] = [
        Self::Elements,
        Self::Compatibility,
        Self::Network,
        Self::Performance,
        Self::Console,
    ];

    /// Tab width in logical pixels; the Compatibility tab leaves room for
    /// its issue count.
    fn width(self) -> f32 {
        match self {
            Self::Elements => 84.0,
            Self::Compatibility => 146.0,
            Self::Network => 92.0,
            Self::Performance => 128.0,
            Self::Console => 92.0,
        }
    }
}

/// Edge of the content area occupied by DevTools.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DockPosition {
    Left,
    Right,
    Top,
    #[default]
    Bottom,
}

/// Parsed element hierarchy, the Compatibility view, and docked-panel
/// scrolling state. Each tab keeps its own scroll position.
pub(crate) struct ElementsPanel {
    rows: Vec<ElementRow>,
    document: Option<HTMLDocument>,
    collapsed: HashSet<NodeID>,
    selected_node: Option<NodeID>,
    hovered_node: Option<NodeID>,
    inspect_hover: bool,
    styles_view: bool,
    style_input: String,
    style_overrides: Vec<(NodeID, String)>,
    computed_styles: Vec<(NodeID, Vec<(String, String)>)>,
    message: Option<&'static str>,
    offset: usize,
    visible: usize,
    wheel_remainder: f64,
    bounds: Option<Rect>,
    dock: DockPosition,
    extent: Option<f64>,
    dragging: bool,
    dock_menu_open: bool,
    tab_menu_open: bool,
    viewport: (f64, f64),
    tab: DockTab,
    /// The Compatibility tab's content. The app fills it with audit results.
    pub(crate) compat: CompatView,
    pub(crate) network: NetworkLog,
    /// How the Network tab shows `network`: columns, sort, column menu.
    network_view: NetworkView,
    pub(crate) console: Console,
    pub(crate) performance: PerformanceLog,
    console_input: String,
    console_history: Vec<String>,
    console_history_index: Option<usize>,
}

impl ElementsPanel {
    /// Parses only the loaded HTML snapshot. No network requests or scripts run.
    pub(crate) fn new(html: Option<&str>) -> Self {
        let mut panel = Self {
            rows: Vec::new(),
            document: None,
            collapsed: HashSet::new(),
            selected_node: None,
            hovered_node: None,
            inspect_hover: false,
            styles_view: false,
            style_input: String::new(),
            style_overrides: Vec::new(),
            computed_styles: Vec::new(),
            message: None,
            offset: 0,
            visible: 0,
            wheel_remainder: 0.0,
            bounds: None,
            dock: DockPosition::Bottom,
            extent: None,
            dragging: false,
            dock_menu_open: false,
            tab_menu_open: false,
            viewport: (0.0, 0.0),
            tab: DockTab::Elements,
            compat: CompatView::new(),
            network: NetworkLog::new(),
            network_view: NetworkView::new(),
            console: Console::new(),
            performance: PerformanceLog::new(),
            console_input: String::new(),
            console_history: Vec::new(),
            console_history_index: None,
        };
        panel.parse_rows(html);
        panel
    }

    /// Shows a newly navigated-to document while the panel stays open.
    ///
    /// Rebuilds the Elements tree from `html` and returns the Compatibility
    /// tab to its not-yet-audited state, since both describe the old page.
    /// The selected tab, the Network table's columns and sort, and the
    /// panel's size are kept. Scrolling returns to the top. The caller
    /// supplies the new page's Network, Console, and Performance data.
    pub(crate) fn load_document(&mut self, html: Option<&str>) {
        self.rows.clear();
        self.document = None;
        self.collapsed.clear();
        self.selected_node = None;
        self.hovered_node = None;
        self.style_overrides.clear();
        self.style_input.clear();
        self.styles_view = false;
        self.message = None;
        self.offset = 0;
        self.wheel_remainder = 0.0;
        self.compat = CompatView::new();
        self.network_view.close_menu();
        // The next `draw` resizes, re-fitting rows around any new footer.
        self.parse_rows(html);
    }

    /// Refreshes the live DOM snapshot while retaining the selected tab and
    /// any tree rows that remain present in the newly serialized document.
    pub(crate) fn update_live_document(&mut self, html: &str) {
        let selected = self.selected_node;
        let _ = self.parse_rows(Some(html));
        if selected.is_some_and(|node| self.rows.iter().any(|row| row.node == node)) {
            self.selected_node = selected;
        } else {
            self.selected_node = None;
        }
    }

    /// Fills the Elements rows from `html`, or sets the status message
    /// explaining why there are none.
    fn parse_rows(&mut self, html: Option<&str>) {
        self.message = None;
        let Some(html) = html else {
            self.message = Some("No loaded HTML available");
            return;
        };
        if html.len() > 1024 * 1024 {
            self.message = Some("HTML exceeds the basic inspector's 1 MiB limit");
            return;
        }
        let Ok(document) = std::panic::catch_unwind(|| html::parse_raw_html(html.to_owned()))
        else {
            self.message = Some("Could not parse loaded HTML");
            return;
        };
        let mut stack = vec![(*document.get_root(), 0)];
        while let Some((id, depth)) = stack.pop() {
            let Some(node) = document.get_node(id) else {
                continue;
            };
            let child_depth = if let html::NodeKind::Element(element) = node.get_kind() {
                self.rows.push((depth, format!("<{}>", element.get_name())));
                depth + 1
            } else {
                depth
            };
            if self.rows.len() >= 20_000 {
                self.message = Some("Element list limited to 20,000 entries");
                break;
            }
            stack.extend(
                node.get_children()
                    .iter()
                    .rev()
                    .map(|child| (*child, child_depth)),
            );
        }
        if self.rows.is_empty() {
            self.message = Some("No HTML elements found in the loaded snapshot");
        }
    }

    fn rebuild_rows(&mut self) {
        fn visit(
            document: &HTMLDocument,
            id: NodeID,
            depth: usize,
            collapsed: &HashSet<NodeID>,
            rows: &mut Vec<ElementRow>,
        ) {
            let Some(node) = document.node(id) else {
                return;
            };
            let NodeKind::Element(element) = node.get_kind() else {
                for child in node.get_children() {
                    visit(document, *child, depth, collapsed, rows);
                }
                return;
            };
            let name = element.get_name();
            let attributes = element.get_attributes();
            let attr_text = attributes
                .iter()
                .map(|attr| format!(" {}=\"{}\"", attr.get_name(), attr.get_value()))
                .collect::<String>();
            let label = format!("<{name}{attr_text}>");
            let child_count = node
                .get_children()
                .iter()
                .filter(|child| {
                    matches!(
                        document.node(**child).map(|node| node.get_kind()),
                        Some(NodeKind::Element(_))
                    )
                })
                .count();
            let inline_style = attributes
                .iter()
                .find(|attribute| attribute.get_name() == "style")
                .map(|attribute| attribute.get_value().clone());
            rows.push(ElementRow {
                depth,
                node: id,
                label,
                selector: ElementsPanel::selector_for_node(document, id),
                has_children: child_count > 0,
                inline_style,
            });
            if rows.len() >= 20_000 || collapsed.contains(&id) {
                return;
            }
            for child in node.get_children() {
                visit(document, *child, depth + 1, collapsed, rows);
                if rows.len() >= 20_000 {
                    return;
                }
            }
        }

        self.rows.clear();
        if let Some(document) = &self.document {
            let children = document
                .node(document.root)
                .map(|node| node.get_children().clone())
                .unwrap_or_default();
            for child in children {
                visit(document, child, 0, &self.collapsed, &mut self.rows);
                if self.rows.len() >= 20_000 {
                    self.message = Some("Element list limited to 20,000 entries");
                    break;
                }
            }
        }
    }

    fn selector_for_node(document: &HTMLDocument, id: NodeID) -> String {
        let mut parts = Vec::new();
        let mut current = Some(id);
        while let Some(node_id) = current {
            let Some(node) = document.node(node_id) else {
                break;
            };
            if let NodeKind::Element(element) = node.get_kind() {
                let tag = element.get_name();
                let part = node
                    .get_parent()
                    .and_then(|parent_id| {
                        let parent = document.node(parent_id)?;
                        let index = parent
                            .get_children()
                            .iter()
                            .filter(|child| {
                                matches!(
                                    document.node(**child).map(|node| node.get_kind()),
                                    Some(NodeKind::Element(_))
                                )
                            })
                            .position(|child| *child == node_id)?
                            + 1;
                        Some(format!("{tag}:nth-child({index})"))
                    })
                    .unwrap_or_else(|| tag.to_owned());
                parts.push(part);
            }
            current = node.get_parent();
        }
        parts.reverse();
        parts.join(" > ")
    }

    /// Whether the Elements tree lists a `<name>` element.
    #[cfg(test)]
    pub(crate) fn shows_element(&self, name: &str) -> bool {
        let tag = format!("<{name}>");
        self.rows
            .iter()
            .any(|row| row.label.starts_with(&tag[..tag.len() - 1]))
    }

    /// Fits the selected dock into the page, clamping its logical-pixel size.
    pub(crate) fn resize(&mut self, width: f64, height: f64) {
        self.viewport = (width, height);
        let top = toolbar::PAGE_TOP as f32;
        let available_w = (width as f32 - 2.0 * INSET).max(0.0);
        let available_h = (height as f32 - INSET - top).max(0.0);
        let vertical = matches!(self.dock, DockPosition::Left | DockPosition::Right);
        let available = if vertical { available_w } else { available_h };
        let maximum = (available - 80.0).max(0.0);
        let extent = (self.extent.unwrap_or((available as f64 * 0.5).min(320.0)) as f32)
            .clamp(160.0_f32.min(maximum), maximum);
        let (x, y, w, h) = match self.dock {
            DockPosition::Left => (INSET, top, extent, available_h),
            DockPosition::Right => (INSET + available_w - extent, top, extent, available_h),
            DockPosition::Top => (INSET, top, available_w, extent),
            DockPosition::Bottom => (INSET, top + available_h - extent, available_w, extent),
        };
        self.bounds = Rect::from_xywh(x, y, w, h);
        let dock_height = f64::from(h);
        let footer = if self.message.is_some() { FOOTER } else { 0.0 };
        let tree = dock_height - f64::from(HEADER + 2.0 * TREE_PAD + footer);
        let tree = if self.tab == DockTab::Console {
            (tree - 34.0).max(0.0)
        } else if self.tab == DockTab::Elements {
            (tree - f64::from(SUBHEADER) - if self.styles_view { 28.0 } else { 0.0 }).max(0.0)
        } else {
            tree
        };
        self.visible = (tree / f64::from(ROW)).max(0.0) as usize;
        self.offset = self.offset.min(self.max_offset());
        let body = dock_height - f64::from(HEADER + 2.0 * TREE_PAD);
        self.compat
            .set_visible((body / f64::from(ROW)).max(0.0) as usize);
    }

    /// Whether the pointer is on the draggable edge facing the page.
    pub(crate) fn resize_at(&self, cursor: Option<(f64, f64)>) -> bool {
        let (Some(b), Some((x, y))) = (self.bounds, cursor) else {
            return false;
        };
        let (x, y) = (x as f32, y as f32);
        match self.dock {
            DockPosition::Left => (x - b.right()).abs() <= 5.0 && y >= b.top() && y <= b.bottom(),
            DockPosition::Right => (x - b.left()).abs() <= 5.0 && y >= b.top() && y <= b.bottom(),
            DockPosition::Top => (y - b.bottom()).abs() <= 5.0 && x >= b.left() && x <= b.right(),
            DockPosition::Bottom => (y - b.top()).abs() <= 5.0 && x >= b.left() && x <= b.right(),
        }
    }

    /// Cursor feedback for the dock's resize edge, including an active drag.
    pub(crate) fn resize_cursor(
        &self,
        cursor: Option<(f64, f64)>,
    ) -> Option<winit::window::CursorIcon> {
        (self.dragging || self.resize_at(cursor)).then_some(
            if matches!(self.dock, DockPosition::Left | DockPosition::Right) {
                winit::window::CursorIcon::EwResize
            } else {
                winit::window::CursorIcon::NsResize
            },
        )
    }

    /// Handles dock controls and captures divider drags until mouse release.
    pub(crate) fn dock_mouse(&mut self, cursor: Option<(f64, f64)>, pressed: bool) -> bool {
        if self.dragging {
            if !pressed {
                self.dragging = false;
            }
            return true;
        }
        if !pressed {
            return false;
        }
        if self.tab_menu_open {
            let selected = self
                .tab_choices()
                .into_iter()
                .find(|(_, rect)| Self::in_rect(Some(*rect), cursor))
                .map(|(tab, _)| tab);
            self.tab_menu_open = false;
            if let Some(tab) = selected {
                self.set_tab(tab);
            }
            return true;
        }
        if self.compact_tabs() && self.tab_at(cursor).is_some() {
            self.tab_menu_open = true;
            self.dock_menu_open = false;
            self.network_view.close_menu();
            self.compat.close_preview();
            return true;
        }
        if Self::in_rect(self.dock_button(), cursor) {
            self.dock_menu_open = !self.dock_menu_open;
            self.network_view.close_menu();
            self.compat.close_preview();
            return true;
        }
        if self.dock_menu_open {
            if let Some((dock, _)) = self
                .dock_controls()
                .into_iter()
                .find(|(_, r)| Self::in_rect(Some(*r), cursor))
            {
                self.dock = dock;
                self.extent = None;
                self.resize(self.viewport.0, self.viewport.1);
            }
            self.dock_menu_open = false;
            return true;
        }
        if self.resize_at(cursor) {
            self.dragging = true;
            return true;
        }
        false
    }

    /// Updates the panel size during a captured drag, even outside its bounds.
    pub(crate) fn drag_to(&mut self, x: f64, y: f64) -> bool {
        if !self.dragging {
            return false;
        }
        let (w, h) = self.viewport;
        self.extent = Some(match self.dock {
            DockPosition::Left => x - f64::from(INSET),
            DockPosition::Right => w - f64::from(INSET) - x,
            DockPosition::Top => y - toolbar::PAGE_TOP,
            DockPosition::Bottom => h - f64::from(INSET) - y,
        });
        self.resize(w, h);
        true
    }

    fn dock_button(&self) -> Option<Rect> {
        let b = self.bounds?;
        if b.height() < HEADER || b.width() < 80.0 {
            return None;
        }
        Rect::from_xywh(b.right() - 60.0, b.top() + 6.0, 24.0, 24.0)
    }

    fn dock_menu_rect(&self) -> Option<Rect> {
        let button = self.dock_button()?;
        Rect::from_xywh(button.right() - 112.0, button.bottom() + 8.0, 112.0, 32.0)
    }

    fn dock_controls(&self) -> Vec<(DockPosition, Rect)> {
        if !self.dock_menu_open {
            return Vec::new();
        }
        let Some(menu) = self.dock_menu_rect() else {
            return Vec::new();
        };
        [
            DockPosition::Left,
            DockPosition::Right,
            DockPosition::Top,
            DockPosition::Bottom,
        ]
        .into_iter()
        .enumerate()
        .filter_map(|(i, dock)| {
            Rect::from_xywh(menu.x() + 4.0 + i as f32 * 26.0, menu.y() + 4.0, 24.0, 24.0)
                .map(|r| (dock, r))
        })
        .collect()
    }

    #[cfg(test)]
    pub(crate) fn tab_choice_center(&self, tab: DockTab) -> (f64, f64) {
        let (_, rect) = self
            .tab_choices()
            .into_iter()
            .find(|(t, _)| *t == tab)
            .unwrap();
        (
            (rect.x() + rect.width() / 2.0) as f64,
            (rect.y() + rect.height() / 2.0) as f64,
        )
    }

    #[cfg(test)]
    pub(crate) fn tab_center(&self, tab: DockTab) -> (f64, f64) {
        let (_, rect) = self.tab_rects().find(|(t, _)| *t == tab).unwrap();
        (
            (rect.left() + rect.width() / 2.0) as f64,
            (rect.top() + rect.height() / 2.0) as f64,
        )
    }

    #[cfg(test)]
    pub(crate) fn close_center(&self) -> (f64, f64) {
        let rect = self.close_rect().unwrap();
        (
            (rect.left() + rect.width() / 2.0) as f64,
            (rect.top() + rect.height() / 2.0) as f64,
        )
    }

    /// The tab currently shown.
    pub(crate) fn tab(&self) -> DockTab {
        self.tab
    }

    /// Shows `tab`.
    pub(crate) fn set_tab(&mut self, tab: DockTab) {
        self.tab = tab;
        self.tab_menu_open = false;
        self.network_view.close_menu();
        self.compat.close_preview();
        self.offset = self.offset.min(self.max_offset());
    }

    pub(crate) fn styles_view(&self) -> bool {
        self.styles_view
    }

    pub(crate) fn inspecting_hover(&self) -> bool {
        self.inspect_hover
    }

    pub(crate) fn set_hovered_node(&mut self, node: Option<NodeID>) -> bool {
        if self.hovered_node == node {
            return false;
        }
        self.hovered_node = node;
        true
    }

    pub(crate) fn set_computed_styles(&mut self, styles: Vec<(NodeID, Vec<(String, String)>)>) {
        self.computed_styles = styles;
    }

    pub(crate) fn highlighted_node(&self) -> Option<NodeID> {
        self.hovered_node.or(self.selected_node)
    }

    pub(crate) fn node_at(&self, cursor: Option<(f64, f64)>) -> Option<NodeID> {
        let bounds = self.bounds?;
        let row = self.row_at(cursor)?;
        self.rows
            .get(self.offset + row)
            .filter(|_| {
                cursor.is_some_and(|(_, y)| y >= f64::from(bounds.top() + HEADER + SUBHEADER))
            })
            .map(|row| row.node)
    }

    pub(crate) fn insert_style_text(&mut self, text: &str) {
        self.style_input.push_str(text);
    }

    pub(crate) fn backspace_style_text(&mut self) {
        self.style_input.pop();
    }

    pub(crate) fn submit_style_override(&mut self) -> Option<(String, String)> {
        let node = self.selected_node?;
        let selector = self
            .rows
            .iter()
            .find(|row| row.node == node)?
            .selector
            .clone();
        let declaration = self.style_input.trim().trim_end_matches(';').to_owned();
        let (property, value) = declaration.split_once(':')?;
        if property.trim().is_empty() || value.trim().is_empty() {
            return None;
        }
        self.style_input.clear();
        self.style_overrides.push((node, declaration.clone()));
        Some((
            selector,
            format!("{}: {} !important", property.trim(), value.trim()),
        ))
    }

    pub(crate) fn current_element_label(&self) -> String {
        let node = self.hovered_node.or(self.selected_node);
        node.and_then(|node| self.rows.iter().find(|row| row.node == node))
            .map_or_else(
                || "Current Element: none".to_owned(),
                |row| format!("Current Element: {}", row.label),
            )
    }

    pub(crate) fn click_style_subtab(&mut self, cursor: Option<(f64, f64)>) -> bool {
        let Some(bounds) = self.bounds else {
            return false;
        };
        let (Some(x), Some(y)) = (cursor.map(|point| point.0), cursor.map(|point| point.1)) else {
            return false;
        };
        let top = f64::from(bounds.top() + HEADER + 2.0);
        if y < top || y > top + 22.0 {
            return false;
        }
        if x >= f64::from(bounds.left() + 7.0) && x < f64::from(bounds.left() + 66.0) {
            self.styles_view = false;
            return true;
        }
        if x >= f64::from(bounds.left() + 70.0) && x < f64::from(bounds.left() + 130.0) {
            self.styles_view = true;
            return true;
        }
        let inspect_left = bounds.right() - 118.0;
        if x >= f64::from(inspect_left) && x < f64::from(bounds.right() - 8.0) {
            self.inspect_hover = !self.inspect_hover;
            if !self.inspect_hover {
                self.hovered_node = None;
            }
            return true;
        }
        false
    }

    /// Inserts text into the Console command line.
    pub(crate) fn insert_console_text(&mut self, text: &str) {
        self.console_input.push_str(text);
        self.console_history_index = None;
    }

    /// Removes the last Unicode character from the Console command line.
    pub(crate) fn backspace_console(&mut self) {
        self.console_input.pop();
    }

    /// Moves through previously submitted Console commands.
    pub(crate) fn console_history(&mut self, older: bool) {
        if self.console_history.is_empty() {
            return;
        }
        let index = self
            .console_history_index
            .unwrap_or(self.console_history.len());
        let next = if older {
            index.saturating_sub(1)
        } else {
            (index + 1).min(self.console_history.len())
        };
        self.console_history_index = Some(next);
        self.console_input = self.console_history.get(next).cloned().unwrap_or_default();
    }

    /// Submits the current command and records it in the history.
    pub(crate) fn submit_console_command(&mut self) -> Option<String> {
        let source = std::mem::take(&mut self.console_input);
        self.console_history_index = None;
        if source.trim().is_empty() {
            return None;
        }
        if self.console_history.last() != Some(&source) {
            self.console_history.push(source.clone());
        }
        Some(source)
    }

    /// Handles a primary click inside the panel body (not on a tab or the
    /// close button). A click closes an open column menu, choosing the item
    /// under the pointer; on the Network tab a click on a column heading
    /// sorts by that column. A click also closes the Compatibility code
    /// preview. Returns whether anything changed.
    pub(crate) fn click(&mut self, cursor: Option<(f64, f64)>) -> bool {
        if self.compat.close_preview() {
            return true;
        }
        if self.network_view.menu_open() {
            if let Some(column) = self.network_view.menu_item_at(cursor) {
                self.network_view.toggle(column);
            }
            self.network_view.close_menu();
            return true;
        }
        if self.tab == DockTab::Network
            && let Some(table) = self.network_table()
            && let Some(column) = self.network_view.heading_at(table, cursor)
        {
            self.network_view.click_heading(column);
            return true;
        }
        if self.tab == DockTab::Elements {
            if self.click_style_subtab(cursor) {
                return true;
            }
            if self.styles_view {
                return false;
            }
            let (Some(bounds), Some((x, y))) = (self.bounds, cursor) else {
                return false;
            };
            let top = f64::from(bounds.top() + HEADER + SUBHEADER + TREE_PAD);
            if y < top {
                return false;
            }
            let row_index = ((y - top) / f64::from(ROW)).floor() as usize + self.offset;
            let Some(row) = self.rows.get(row_index).cloned() else {
                return false;
            };
            let indent_left = f64::from(bounds.left() + 14.0 + row.depth as f32 * INDENT);
            if row.has_children && x >= indent_left && x < indent_left + 12.0 {
                if !self.collapsed.insert(row.node) {
                    self.collapsed.remove(&row.node);
                }
                self.rebuild_rows();
                return true;
            }
            self.selected_node = Some(row.node);
            return true;
        }
        false
    }

    /// Handles a secondary (right) click. On the Network table it opens the
    /// column menu at the pointer; on a Compatibility finding it previews
    /// the code that fails; elsewhere it closes the menu. Returns whether
    /// anything changed.
    pub(crate) fn context_click(&mut self, cursor: Option<(f64, f64)>) -> bool {
        if self.tab == DockTab::Compatibility {
            return self.compat.context_click(cursor);
        }
        if self.tab == DockTab::Network
            && let (Some(table), Some(bounds), Some(point)) =
                (self.network_table(), self.bounds, cursor)
            && Self::in_rect(Some(table), cursor)
        {
            self.network_view.open_menu(point, bounds);
            return true;
        }
        self.network_view.close_menu()
    }

    /// Closes the column menu or the Compatibility code preview, if open, so
    /// Escape dismisses it before the panel. Returns whether one was open.
    pub(crate) fn dismiss_menu(&mut self) -> bool {
        std::mem::take(&mut self.tab_menu_open)
            | std::mem::take(&mut self.dock_menu_open)
            | self.compat.close_preview()
            | self.network_view.close_menu()
    }

    /// The Network table's area: below the tab strip, inside the panel.
    fn network_table(&self) -> Option<Rect> {
        let bounds = self.bounds?;
        Rect::from_ltrb(
            bounds.left(),
            bounds.top() + HEADER,
            bounds.right(),
            bounds.bottom() - TREE_PAD,
        )
    }

    pub(crate) fn set_network(&mut self, network: NetworkLog) {
        self.network = network;
        self.offset = self.offset.min(self.max_offset());
    }

    pub(crate) fn set_console(&mut self, console: Console) {
        self.console = console;
        self.offset = if self.tab == DockTab::Console {
            self.max_offset()
        } else {
            self.offset.min(self.max_offset())
        };
    }

    pub(crate) fn set_performance(&mut self, performance: PerformanceLog) {
        self.performance = performance;
        self.offset = self.offset.min(self.max_offset());
    }

    pub(crate) fn clear_active(&mut self) {
        match self.tab {
            DockTab::Network => self.network.clear(),
            DockTab::Console => self.console.clear(),
            DockTab::Performance => self.performance.clear(),
            DockTab::Elements | DockTab::Compatibility => {}
        }
        self.offset = 0;
    }

    fn compact_tabs(&self) -> bool {
        let total: f32 = DockTab::ALL.into_iter().map(DockTab::width).sum();
        self.bounds.is_some_and(|b| b.width() - 80.0 < total)
    }

    fn tab_choices(&self) -> Vec<(DockTab, Rect)> {
        let Some(b) = self.bounds else {
            return Vec::new();
        };
        DockTab::ALL
            .into_iter()
            .enumerate()
            .filter_map(|(i, tab)| {
                Rect::from_xywh(
                    b.left() + 6.0,
                    b.top() + HEADER + 4.0 + i as f32 * 28.0,
                    (b.width() - 12.0).min(220.0),
                    28.0,
                )
                .map(|rect| (tab, rect))
            })
            .collect()
    }

    /// Header tabs retain their natural width; narrow docks show a selector.
    fn tab_rects(&self) -> impl Iterator<Item = (DockTab, Rect)> + '_ {
        let mut left = self.bounds.map_or(0.0, |b| b.left() + 6.0);
        let compact = self.compact_tabs();
        DockTab::ALL.into_iter().filter_map(move |tab| {
            let bounds = self.bounds?;
            if compact && tab != self.tab {
                return None;
            }
            let width = if compact {
                (bounds.width() - 80.0).max(0.0)
            } else {
                tab.width()
            };
            let rect = Rect::from_xywh(left, bounds.top(), width, HEADER.min(bounds.height()))?;
            left += width;
            Some((tab, rect))
        })
    }

    /// The header tab under `cursor`, if any.
    pub(crate) fn tab_at(&self, cursor: Option<(f64, f64)>) -> Option<DockTab> {
        self.tab_rects()
            .find(|(_, rect)| Self::in_rect(Some(*rect), cursor))
            .map(|(tab, _)| tab)
    }

    fn tab_label(&self, tab: DockTab) -> String {
        match (tab, self.compat.issue_count()) {
            (DockTab::Elements, _) => "Elements".to_owned(),
            (DockTab::Compatibility, Some(count)) => format!("Compatibility ({count})"),
            (DockTab::Compatibility, None) => "Compatibility".to_owned(),
            (DockTab::Network, _) => format!("Network ({})", self.network.entries().len()),
            (DockTab::Performance, _) => {
                format!("Performance ({})", self.performance.entries().len())
            }
            (DockTab::Console, _) => format!("Console ({})", self.console.entries().len()),
        }
    }

    fn max_offset(&self) -> usize {
        self.active_row_count()
            .saturating_sub(self.page_rows().max(1))
    }

    /// Rows of the active tab that fit at once. The Performance timeline
    /// and the Network table give room to their heading rows.
    fn page_rows(&self) -> usize {
        match self.tab {
            DockTab::Performance => self.visible.saturating_sub(1),
            DockTab::Network => self.network_table().map_or(0, |table| {
                ((table.height() - network_table::HEADING) / ROW).max(0.0) as usize
            }),
            _ => self.visible,
        }
    }

    fn active_row_count(&self) -> usize {
        match self.tab {
            DockTab::Elements => self.rows.len(),
            DockTab::Compatibility => 0,
            DockTab::Network => self.network.entries().len(),
            DockTab::Performance => self.performance.entries().len(),
            DockTab::Console => self.console.entries().len(),
        }
    }

    /// Scrolls the active tab by rows (fractional wheel deltas are
    /// accumulated).
    pub(crate) fn scroll(&mut self, rows: f64) {
        if self.tab == DockTab::Compatibility {
            self.compat.scroll(rows);
            return;
        }
        self.wheel_remainder += rows;
        let whole = self.wheel_remainder.trunc() as isize;
        self.wheel_remainder -= whole as f64;
        self.offset = self
            .offset
            .saturating_add_signed(whole)
            .min(self.max_offset());
    }

    /// Handles navigation keys while the inspector has keyboard focus.
    pub(crate) fn key(&mut self, key: &winit::keyboard::NamedKey) {
        use winit::keyboard::NamedKey;
        if self.tab == DockTab::Compatibility {
            self.compat.key(key);
            return;
        }
        self.wheel_remainder = 0.0;
        match key {
            NamedKey::ArrowDown => self.scroll(1.0),
            NamedKey::ArrowUp => self.scroll(-1.0),
            NamedKey::PageDown => self.scroll(self.page_rows().max(1) as f64),
            NamedKey::PageUp => self.scroll(-(self.page_rows().max(1) as f64)),
            NamedKey::Home => self.offset = 0,
            NamedKey::End => self.offset = self.max_offset(),
            _ => {}
        }
    }

    fn close_rect(&self) -> Option<Rect> {
        let bounds = self.bounds?;
        if bounds.width() < 44.0 || bounds.height() < 30.0 {
            return None;
        }
        let size = 24.0;
        Rect::from_xywh(bounds.right() - 8.0 - size, bounds.top() + 6.0, size, size)
    }

    fn in_rect(rect: Option<Rect>, cursor: Option<(f64, f64)>) -> bool {
        let (Some(rect), Some((x, y))) = (rect, cursor) else {
            return false;
        };
        x >= f64::from(rect.left())
            && x < f64::from(rect.right())
            && y >= f64::from(rect.top())
            && y < f64::from(rect.bottom())
    }

    /// Whether the pointer belongs to the panel rather than the webpage below.
    pub(crate) fn contains(&self, cursor: Option<(f64, f64)>) -> bool {
        Self::in_rect(self.bounds, cursor)
            || (self.tab_menu_open
                && self
                    .tab_choices()
                    .iter()
                    .any(|(_, rect)| Self::in_rect(Some(*rect), cursor)))
            || (self.dock_menu_open && Self::in_rect(self.dock_menu_rect(), cursor))
    }

    /// Hit-tests the Close (×) control, in logical pixels.
    pub(crate) fn close_at(&self, cursor: Option<(f64, f64)>) -> bool {
        Self::in_rect(self.close_rect(), cursor)
    }

    /// Index into the visible rows under `cursor`, used for hover feedback.
    fn row_at(&self, cursor: Option<(f64, f64)>) -> Option<usize> {
        let bounds = self.bounds?;
        let (x, y) = cursor?;
        if !self.contains(cursor) || x >= f64::from(bounds.right() - SCROLLBAR_GUTTER) {
            return None;
        }
        let top = f64::from(bounds.top() + HEADER + SUBHEADER + TREE_PAD);
        let index = ((y - top) / f64::from(ROW)).floor();
        (self.tab == DockTab::Elements
            && !self.styles_view
            && index >= 0.0
            && (index as usize)
                < self
                    .visible
                    .min(self.rows.len().saturating_sub(self.offset)))
        .then_some(index as usize)
    }

    /// Draws the dock with its positioning popup above the active tab content.
    pub(crate) fn draw(
        &mut self,
        frame: &mut Pixmap,
        scale: f64,
        dark: bool,
        cursor: Option<(f64, f64)>,
        ui_font: Option<&FontVec>,
        mono_font: Option<&FontVec>,
    ) {
        self.draw_content(frame, scale, dark, cursor, ui_font, mono_font);
        let palette = toolbar::palette(dark);
        let transform = Transform::from_scale(scale as f32, scale as f32);
        if self.tab_menu_open {
            let choices = self.tab_choices();
            if let (Some((_, first)), Some((_, last))) = (choices.first(), choices.last())
                && let Some(rect) =
                    Rect::from_ltrb(first.left(), first.top(), last.right(), last.bottom())
            {
                crate::context_menu::draw_menu_shadow(frame, Some(rect), 6.0, scale as f32);
                if let Some(path) =
                    toolbar::rounded_rect(rect.x(), rect.y(), rect.width(), rect.height(), 6.0)
                {
                    toolbar::fill(frame, &path, palette.panel, transform);
                    toolbar::stroke(frame, &path, palette.panel_border, 1.0, transform);
                }
                for (tab, row) in choices {
                    if (tab == self.tab || Self::in_rect(Some(row), cursor))
                        && let Some(path) = toolbar::rounded_rect(
                            row.x() + 2.0,
                            row.y() + 2.0,
                            row.width() - 4.0,
                            row.height() - 4.0,
                            4.0,
                        )
                    {
                        toolbar::fill(frame, &path, palette.hover, transform);
                    }
                    if let Some(font) = ui_font {
                        let s = scale as f32;
                        toolbar::draw_text(
                            frame,
                            font,
                            TITLE_SIZE * s,
                            (row.x() + 10.0) * s,
                            (row.y() + 18.0) * s,
                            (row.right() - 8.0) * s,
                            if tab == self.tab {
                                palette.accent
                            } else {
                                palette.text
                            },
                            &self.tab_label(tab),
                        );
                    }
                }
            }
        }
        if self.dock_menu_open
            && let Some(rect) = self.dock_menu_rect()
        {
            crate::context_menu::draw_menu_shadow(frame, Some(rect), 6.0, scale as f32);
            if let Some(path) =
                toolbar::rounded_rect(rect.x(), rect.y(), rect.width(), rect.height(), 6.0)
            {
                toolbar::fill(frame, &path, palette.panel, transform);
                toolbar::stroke(frame, &path, palette.panel_border, 1.0, transform);
            }
        }
        for (dock, rect) in self
            .dock_button()
            .map(|r| (self.dock, r))
            .into_iter()
            .chain(self.dock_controls())
        {
            if (dock == self.dock || Self::in_rect(Some(rect), cursor))
                && let Some(path) = toolbar::rounded_rect(rect.x(), rect.y(), 24.0, 24.0, 4.0)
            {
                toolbar::fill(frame, &path, palette.hover, transform);
            }
            if let Some(outline) =
                toolbar::rounded_rect(rect.x() + 5.0, rect.y() + 5.0, 14.0, 14.0, 2.0)
            {
                toolbar::stroke(frame, &outline, palette.text_muted, 1.0, transform);
            }
            let (x, y, w, h) = match dock {
                DockPosition::Left => (5.0, 5.0, 5.0, 14.0),
                DockPosition::Right => (14.0, 5.0, 5.0, 14.0),
                DockPosition::Top => (5.0, 5.0, 14.0, 5.0),
                DockPosition::Bottom => (5.0, 14.0, 14.0, 5.0),
            };
            if let Some(r) = Rect::from_xywh(rect.x() + x, rect.y() + y, w, h) {
                toolbar::fill(
                    frame,
                    &PathBuilder::from_rect(r),
                    if dock == self.dock {
                        palette.accent
                    } else {
                        palette.text_muted
                    },
                    transform,
                );
            }
        }
    }

    /// Draws the dock and any open positioning menu.
    ///
    /// `cursor` is in logical pixels and drives hover feedback. The header uses
    /// `ui_font`; the element tree uses `mono_font`, falling back to `ui_font`.
    fn draw_content(
        &mut self,
        frame: &mut Pixmap,
        scale: f64,
        dark: bool,
        cursor: Option<(f64, f64)>,
        ui_font: Option<&FontVec>,
        mono_font: Option<&FontVec>,
    ) {
        self.resize(
            f64::from(frame.width()) / scale,
            f64::from(frame.height()) / scale,
        );
        let Some(bounds) = self.bounds else {
            return;
        };
        let palette = toolbar::palette(dark);
        let colors = Colors::new(dark);
        let s = scale as f32;
        let transform = Transform::from_scale(s, s);

        // Body: square top edge (docked against the page), bottom corners
        // rounded to match the page card they sit inside.
        if let Some(body) = docked_rect(bounds, toolbar::PAGE_RADIUS) {
            toolbar::fill(frame, &body, colors.background, transform);
        }
        let header_height = HEADER.min(bounds.height());
        if let Some(header) =
            Rect::from_xywh(bounds.left(), bounds.top(), bounds.width(), header_height)
        {
            toolbar::fill(
                frame,
                &PathBuilder::from_rect(header),
                colors.header,
                transform,
            );
        }
        hairline(
            frame,
            bounds.left(),
            bounds.right(),
            bounds.top(),
            colors.border,
            transform,
        );
        if bounds.height() > HEADER {
            hairline(
                frame,
                bounds.left(),
                bounds.right(),
                bounds.top() + HEADER - 1.0,
                colors.separator,
                transform,
            );
        }

        // Keep the draggable divider inside the panel's painted bounds.
        let divider = match self.dock {
            DockPosition::Left => {
                Rect::from_xywh(bounds.right() - 1.0, bounds.top(), 1.0, bounds.height())
            }
            DockPosition::Right => {
                Rect::from_xywh(bounds.left(), bounds.top(), 1.0, bounds.height())
            }
            DockPosition::Top => {
                Rect::from_xywh(bounds.left(), bounds.bottom() - 1.0, bounds.width(), 1.0)
            }
            DockPosition::Bottom => {
                Rect::from_xywh(bounds.left(), bounds.top(), bounds.width(), 1.0)
            }
        };
        if let Some(rect) = divider {
            toolbar::fill(
                frame,
                &PathBuilder::from_rect(rect),
                if self.dragging || self.resize_at(cursor) {
                    palette.accent
                } else {
                    colors.separator
                },
                transform,
            );
        }

        if let Some(close) = self.close_rect() {
            let hovered = Self::in_rect(Some(close), cursor);
            if hovered
                && let Some(path) =
                    toolbar::rounded_rect(close.x(), close.y(), close.width(), close.height(), 6.0)
            {
                toolbar::fill(frame, &path, palette.hover, transform);
            }
            let (cx, cy) = (
                close.x() + close.width() / 2.0,
                close.y() + close.height() / 2.0,
            );
            let mut cross = PathBuilder::new();
            cross.move_to(cx - 4.0, cy - 4.0);
            cross.line_to(cx + 4.0, cy + 4.0);
            cross.move_to(cx + 4.0, cy - 4.0);
            cross.line_to(cx - 4.0, cy + 4.0);
            if let Some(path) = cross.finish() {
                let color = if hovered {
                    palette.text
                } else {
                    palette.text_muted
                };
                toolbar::stroke(frame, &path, color, 1.5, transform);
            }
        }

        if self.tab == DockTab::Compatibility {
            if let Some(body) = Rect::from_ltrb(
                bounds.left(),
                bounds.top() + HEADER + TREE_PAD,
                bounds.right(),
                bounds.bottom() - TREE_PAD,
            ) {
                self.compat
                    .draw(frame, body, scale, dark, cursor, ui_font, mono_font);
            }
            if let Some(ui_font) = ui_font.or(mono_font) {
                self.draw_header(frame, s, dark, cursor, ui_font);
            }
            return;
        }

        // Every tab draws its header strip, headings, and tables in the UI
        // font; only code-like content (tags, console output) is monospace.
        let header_font = ui_font.or(mono_font);
        if self.tab == DockTab::Performance {
            let body_top = bounds.top() + HEADER + TREE_PAD;
            self.draw_performance(frame, s, palette, colors, bounds, body_top, header_font);
            if let Some(font) = header_font {
                self.draw_header(frame, s, dark, cursor, font);
            }
            return;
        }

        if self.tab == DockTab::Elements {
            if let Some(font) = mono_font.or(ui_font) {
                self.draw_elements_view(
                    frame,
                    s,
                    palette,
                    colors,
                    bounds,
                    cursor,
                    font,
                    header_font,
                );
            }
            if let Some(font) = header_font {
                self.draw_header(frame, s, dark, cursor, font);
            }
            return;
        }

        if self.tab == DockTab::Network {
            if let Some(table) = self.network_table() {
                self.network_view.draw(
                    frame,
                    s,
                    &palette,
                    &colors,
                    table,
                    &self.network,
                    self.offset,
                    self.page_rows(),
                    cursor,
                    header_font,
                );
                self.draw_scrollbar(
                    frame,
                    s,
                    &colors,
                    bounds,
                    table.top() + network_table::HEADING,
                );
            }
            if let Some(font) = header_font {
                self.draw_header(frame, s, dark, cursor, font);
            }
            self.network_view
                .draw_menu(frame, s, dark, cursor, header_font);
            return;
        }

        if self.tab == DockTab::Console {
            let tree_top = bounds.top() + HEADER + TREE_PAD;
            let tree_bottom = bounds.bottom();
            let rows_shown = self
                .visible
                .min(self.active_row_count().saturating_sub(self.offset));
            if let Some(font) = mono_font.or(ui_font) {
                self.draw_console(
                    frame,
                    s,
                    palette,
                    colors,
                    bounds,
                    tree_top,
                    tree_bottom,
                    rows_shown,
                    font,
                );
            }
            if let Some(font) = header_font {
                self.draw_header(frame, s, dark, cursor, font);
            }
            return;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_elements_view(
        &self,
        frame: &mut Pixmap,
        s: f32,
        palette: toolbar::Palette,
        colors: Colors,
        bounds: Rect,
        cursor: Option<(f64, f64)>,
        font: &FontVec,
        _header_font: Option<&FontVec>,
    ) {
        let device = |value: f32| value * s;
        let transform = Transform::from_scale(s, s);
        let subtop = bounds.top() + HEADER + 2.0;
        let selected_label = self.current_element_label();
        for (left, label, selected) in [
            (bounds.left() + 10.0, "HTML", !self.styles_view),
            (bounds.left() + 72.0, "Styles", self.styles_view),
        ] {
            toolbar::draw_text(
                frame,
                font,
                device(SMALL_SIZE),
                device(left),
                device(subtop + 17.0),
                device(left + 56.0),
                if selected {
                    palette.text
                } else {
                    palette.text_muted
                },
                label,
            );
            if selected && let Some(rect) = Rect::from_xywh(left - 2.0, subtop + 22.0, 48.0, 2.0) {
                toolbar::fill(
                    frame,
                    &PathBuilder::from_rect(rect),
                    palette.accent,
                    transform,
                );
            }
        }
        let inspect = if self.inspect_hover {
            "Inspect: On"
        } else {
            "Inspect: Off"
        };
        toolbar::draw_text(
            frame,
            font,
            device(SMALL_SIZE),
            device(bounds.right() - 110.0),
            device(subtop + 17.0),
            device(bounds.right() - 12.0),
            if self.inspect_hover {
                palette.accent
            } else {
                palette.text_muted
            },
            inspect,
        );
        let body_top = bounds.top() + HEADER + SUBHEADER;
        toolbar::draw_text(
            frame,
            font,
            device(SMALL_SIZE),
            device(bounds.left() + 14.0),
            device(body_top - 3.0),
            device(bounds.right() - 14.0),
            palette.text_muted,
            &selected_label,
        );

        let clip = device(bounds.right() - SCROLLBAR_GUTTER);
        if self.styles_view {
            let selected = self
                .selected_node
                .and_then(|node| self.rows.iter().find(|row| row.node == node));
            let top = body_top + TREE_PAD + 4.0;
            let mut lines = vec![selected.map_or_else(
                || "Select an element in the HTML view to inspect its styles".to_owned(),
                |row| format!("Selector: {}", row.selector),
            )];
            if let Some(row) = selected {
                if let Some((_, properties)) = self
                    .computed_styles
                    .iter()
                    .find(|(node, _)| *node == row.node)
                {
                    lines.extend(
                        properties
                            .iter()
                            .map(|(name, value)| format!("{name}: {value}")),
                    );
                }
                lines.push(format!(
                    "Inline style: {}",
                    row.inline_style.as_deref().unwrap_or("(none)")
                ));
                lines.extend(
                    self.style_overrides
                        .iter()
                        .filter(|(node, _)| *node == row.node)
                        .map(|(_, rule)| format!("Temporary: {rule}")),
                );
            }
            for (index, line) in lines.iter().take(self.visible.max(1)).enumerate() {
                toolbar::draw_text(
                    frame,
                    font,
                    device(TREE_SIZE),
                    device(bounds.left() + 14.0),
                    device(top + index as f32 * ROW + 12.0),
                    clip,
                    palette.text,
                    line,
                );
            }
            let input_top = bounds.bottom() - 25.0;
            hairline(
                frame,
                bounds.left() + 10.0,
                bounds.right() - 10.0,
                input_top - 8.0,
                colors.separator,
                transform,
            );
            toolbar::draw_text(
                frame,
                font,
                device(TREE_SIZE),
                device(bounds.left() + 14.0),
                device(bounds.bottom() - 8.0),
                clip,
                palette.text,
                &format!("Temporary CSS > {}", self.style_input),
            );
            return;
        }

        let top = body_top + TREE_PAD;
        let rows_shown = self
            .visible
            .min(self.rows.len().saturating_sub(self.offset));
        if let Some(row) = self.row_at(cursor)
            && let Some(rect) =
                Rect::from_xywh(bounds.left(), top + row as f32 * ROW, bounds.width(), ROW)
        {
            toolbar::fill(
                frame,
                &PathBuilder::from_rect(rect),
                colors.row_hover,
                transform,
            );
        }
        for (index, row) in self
            .rows
            .iter()
            .skip(self.offset)
            .take(rows_shown)
            .enumerate()
        {
            let row_top = top + index as f32 * ROW;
            let baseline = row_top + ROW / 2.0 + 4.0;
            if self.selected_node == Some(row.node)
                && let Some(rect) = Rect::from_xywh(bounds.left(), row_top, bounds.width(), ROW)
            {
                toolbar::fill(
                    frame,
                    &PathBuilder::from_rect(rect),
                    palette.hover,
                    transform,
                );
            }
            let indent = bounds.left()
                + 14.0
                + (row.depth as f32 * INDENT).min((bounds.width() - 120.0).max(0.0));
            let marker = if row.has_children {
                if self.collapsed.contains(&row.node) {
                    "+ "
                } else {
                    "- "
                }
            } else {
                "  "
            };
            let pen = toolbar::draw_text(
                frame,
                font,
                device(TREE_SIZE),
                device(indent),
                device(baseline),
                clip,
                colors.punctuation,
                marker,
            );
            toolbar::draw_text(
                frame,
                font,
                device(TREE_SIZE),
                pen,
                device(baseline),
                clip,
                colors.tag,
                &row.label,
            );
        }
        if self.rows.len() > self.visible && self.visible > 0 {
            self.draw_scrollbar(frame, s, &colors, bounds, top);
        }
        if let Some(message) = self.message {
            toolbar::draw_text(
                frame,
                font,
                device(SMALL_SIZE),
                device(bounds.left() + 14.0),
                device(bounds.bottom() - 8.0),
                clip,
                palette.text_muted,
                message,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_console(
        &self,
        frame: &mut Pixmap,
        s: f32,
        palette: toolbar::Palette,
        colors: Colors,
        bounds: Rect,
        top: f32,
        bottom: f32,
        rows_shown: usize,
        font: &FontVec,
    ) {
        let device = |value: f32| value * s;
        let input_top = (bottom - 27.0).max(top);
        let clip = device(bounds.right() - SCROLLBAR_GUTTER);
        for (index, entry) in self
            .console
            .entries()
            .iter()
            .skip(self.offset)
            .take(rows_shown)
            .enumerate()
        {
            let row_top = top + index as f32 * ROW + 13.0;
            if row_top >= input_top - 4.0 {
                break;
            }
            let color = match entry.level {
                Level::Log => palette.text,
                Level::Warn => toolbar::rgba(0xd9, 0x77, 0x06, 255),
                Level::Error => toolbar::rgba(0xdc, 0x26, 0x26, 255),
            };
            let prefix = match entry.level {
                Level::Log => "log",
                Level::Warn => "warn",
                Level::Error => "error",
            };
            let text = format!("[{prefix}] {}", entry.message);
            toolbar::draw_text(
                frame,
                font,
                device(TREE_SIZE),
                device(bounds.left() + 14.0),
                device(row_top),
                clip,
                color,
                &text,
            );
        }
        if self.console.entries().len() > self.visible && self.visible > 0 {
            let track_height = (input_top - TREE_PAD - top).max(0.0);
            let thumb_height = (track_height * self.visible as f32
                / self.console.entries().len() as f32)
                .max(24.0);
            let progress = self.offset as f32 / self.max_offset().max(1) as f32;
            let thumb_top = top + (track_height - thumb_height).max(0.0) * progress;
            if let Some(path) = toolbar::rounded_rect(
                bounds.right() - 9.0,
                thumb_top,
                5.0,
                thumb_height.min(track_height),
                2.5,
            ) {
                toolbar::fill(frame, &path, colors.scrollbar, Transform::from_scale(s, s));
            }
        }
        hairline(
            frame,
            bounds.left() + 10.0,
            bounds.right() - 10.0,
            input_top - 5.0,
            colors.separator,
            Transform::from_scale(s, s),
        );
        toolbar::draw_text(
            frame,
            font,
            device(TREE_SIZE),
            device(bounds.left() + 14.0),
            device(bottom - 8.0),
            clip,
            palette.text,
            &format!("> {}", self.console_input),
        );
    }

    /// The Performance tab's header subtitle: event count, timeline span,
    /// and how to start over.
    fn performance_summary(&self) -> String {
        let events = self.performance.entries().len();
        if events == 0 {
            return "No events yet · load or resize a page".to_owned();
        }
        format!(
            "{events} events over {} · Delete clears",
            format_ms(self.performance.span().as_secs_f64() * 1000.0)
        )
    }

    /// Draws the Performance timeline below `top`: a time axis, then one row
    /// per event with its label, duration, and a bar placed on the shared
    /// axis and colored by category. `s` is the device scale.
    #[allow(clippy::too_many_arguments)]
    fn draw_performance(
        &self,
        frame: &mut Pixmap,
        s: f32,
        palette: toolbar::Palette,
        colors: Colors,
        bounds: Rect,
        top: f32,
        font: Option<&FontVec>,
    ) {
        let transform = Transform::from_scale(s, s);
        let device = |value: f32| value * s;
        // Bars and gridlines are drawn even when no font loaded; text is not.
        let text = |frame: &mut Pixmap,
                    size: f32,
                    left: f32,
                    baseline: f32,
                    right: f32,
                    color: Color,
                    content: &str| {
            if let Some(font) = font {
                toolbar::draw_text(
                    frame,
                    font,
                    device(size),
                    device(left),
                    device(baseline),
                    device(right),
                    color,
                    content,
                );
            }
        };
        let geometry = TimelineGeometry::new(bounds);
        let axis_baseline = top + 13.0;
        let rows_top = top + ROW;
        let rows_bottom = bounds.bottom() - TREE_PAD;
        let span_ms = self.performance.span().as_secs_f64() * 1000.0;

        // Column headings and the time axis with gridlines through the rows.
        for (heading, left, right) in [
            ("Event", geometry.label_left, geometry.duration_left),
            ("Time", geometry.duration_left, geometry.timeline_left),
        ] {
            text(
                frame,
                SMALL_SIZE,
                left,
                axis_baseline,
                right - 6.0,
                palette.text_muted,
                heading,
            );
        }
        let timeline_width = geometry.timeline_right - geometry.timeline_left;
        if timeline_width > 40.0 {
            for tick in 0..=AXIS_TICKS {
                let fraction = tick as f32 / AXIS_TICKS as f32;
                let x = geometry.timeline_left + timeline_width * fraction;
                if let Some(rect) = Rect::from_xywh(x, rows_top - 4.0, 1.0, rows_bottom - rows_top)
                {
                    toolbar::fill(
                        frame,
                        &PathBuilder::from_rect(rect),
                        colors.guide,
                        transform,
                    );
                }
                if span_ms <= 0.0 {
                    // An empty timeline has no scale to label.
                    continue;
                }
                let label = format_ms(span_ms * f64::from(fraction));
                let width = font.map_or(0.0, |font| {
                    toolbar::text_advance(font, device(SMALL_SIZE), &label) / s
                });
                // Keep the first and last labels inside the timeline.
                let left = (x - width / 2.0)
                    .max(geometry.timeline_left)
                    .min(geometry.timeline_right - width);
                text(
                    frame,
                    SMALL_SIZE,
                    left,
                    axis_baseline,
                    geometry.timeline_right,
                    palette.text_muted,
                    &label,
                );
            }
        }
        hairline(
            frame,
            bounds.left(),
            bounds.right(),
            rows_top - 4.0,
            colors.separator,
            transform,
        );

        let rows_shown = self
            .page_rows()
            .min(self.performance.entries().len().saturating_sub(self.offset));
        for (index, event) in self
            .performance
            .entries()
            .iter()
            .skip(self.offset)
            .take(rows_shown)
            .enumerate()
        {
            let row_top = rows_top + index as f32 * ROW;
            let baseline = row_top + ROW / 2.0 + 4.0;
            if index % 2 == 1
                && let Some(row) = Rect::from_xywh(bounds.left(), row_top, bounds.width(), ROW)
            {
                toolbar::fill(
                    frame,
                    &PathBuilder::from_rect(row),
                    colors.row_hover,
                    transform,
                );
            }
            let color = category_color(event.category);
            if let Some(path) = toolbar::rounded_rect(
                geometry.label_left,
                row_top + ROW / 2.0 - 4.0,
                8.0,
                8.0,
                2.0,
            ) {
                toolbar::fill(frame, &path, color, transform);
            }
            text(
                frame,
                TREE_SIZE,
                geometry.label_left + 14.0,
                baseline,
                geometry.duration_left - 8.0,
                palette.text,
                &event.label,
            );
            text(
                frame,
                TREE_SIZE,
                geometry.duration_left,
                baseline,
                geometry.timeline_left - 8.0,
                palette.text_muted,
                &format_ms(event.duration_ms()),
            );
            if let Some((left, width)) = geometry.bar(self.performance.bar_fraction(event))
                && let Some(path) =
                    toolbar::rounded_rect(left, row_top + 5.0, width, ROW - 10.0, 2.0)
            {
                toolbar::fill(frame, &path, color, transform);
            }
        }

        self.draw_scrollbar(frame, s, &colors, bounds, rows_top);
    }

    /// Draws the active tab's scrollbar thumb along the panel's right edge,
    /// over a track from `top` to the panel's bottom padding, when its rows
    /// overflow. `s` is the device scale.
    fn draw_scrollbar(&self, frame: &mut Pixmap, s: f32, colors: &Colors, bounds: Rect, top: f32) {
        let total = self.active_row_count();
        let page = self.page_rows();
        if total <= page || page == 0 {
            return;
        }
        let track_height = (bounds.bottom() - TREE_PAD - top).max(0.0);
        let thumb_height = (track_height * page as f32 / total as f32).max(24.0);
        let progress = self.offset as f32 / self.max_offset().max(1) as f32;
        let thumb_top = top + (track_height - thumb_height).max(0.0) * progress;
        if let Some(path) = toolbar::rounded_rect(
            bounds.right() - 9.0,
            thumb_top,
            5.0,
            thumb_height.min(track_height),
            2.5,
        ) {
            toolbar::fill(frame, &path, colors.scrollbar, Transform::from_scale(s, s));
        }
    }

    /// Draws the header text: the tabs (active one underlined), a muted
    /// description of the active tab, and a keyboard hint beside the close
    /// button. `s` is the device scale.
    fn draw_header(
        &self,
        frame: &mut Pixmap,
        s: f32,
        dark: bool,
        cursor: Option<(f64, f64)>,
        ui_font: &FontVec,
    ) {
        let Some(bounds) = self.bounds else {
            return;
        };
        if bounds.height() < HEADER {
            return;
        }
        let palette = toolbar::palette(dark);
        let transform = Transform::from_scale(s, s);
        let device = |value: f32| value * s;
        let baseline = bounds.top() + HEADER / 2.0 + 4.5;
        let content_right = bounds.right() - 72.0;
        let mut subtitle_left = bounds.left() + 14.0;
        for (tab, rect) in self.tab_rects() {
            let label = if self.compact_tabs() {
                format!("{}  ▾", self.tab_label(tab))
            } else {
                self.tab_label(tab)
            };
            let active = tab == self.tab;
            if !active
                && Self::in_rect(Some(rect), cursor)
                && let Some(path) = toolbar::rounded_rect(
                    rect.x() + 2.0,
                    rect.y() + 5.0,
                    rect.width() - 4.0,
                    rect.height() - 10.0,
                    6.0,
                )
            {
                toolbar::fill(frame, &path, palette.hover, transform);
            }
            let width = toolbar::text_advance(ui_font, device(TITLE_SIZE), &label) / s;
            let left = rect.left() + ((rect.width() - width) / 2.0).max(4.0);
            toolbar::draw_text(
                frame,
                ui_font,
                device(TITLE_SIZE),
                device(left),
                device(baseline),
                device(rect.right().min(content_right)),
                if active {
                    palette.text
                } else {
                    palette.text_muted
                },
                &label,
            );
            if active
                && let Some(underline) = Rect::from_xywh(
                    rect.left() + 4.0,
                    bounds.top() + HEADER - 2.0,
                    rect.width() - 8.0,
                    2.0,
                )
            {
                toolbar::fill(
                    frame,
                    &PathBuilder::from_rect(underline),
                    palette.accent,
                    transform,
                );
            }
            subtitle_left = rect.right() + 12.0;
        }
        let hint = "Esc to close";
        let hint_width = toolbar::text_advance(ui_font, device(SMALL_SIZE), hint) / s;
        let hint_left = content_right - 4.0 - hint_width;
        let subtitle = match self.tab {
            DockTab::Elements => "HTML snapshot · read-only".to_owned(),
            DockTab::Compatibility => self.compat.summary(),
            DockTab::Network => "Completed resource requests · session log".to_owned(),
            DockTab::Performance => self.performance_summary(),
            DockTab::Console => "Enter runs JavaScript · ↑/↓ command history".to_owned(),
        };
        let subtitle_width = toolbar::text_advance(ui_font, device(SMALL_SIZE), &subtitle) / s;
        let show_hint = hint_left > subtitle_left + subtitle_width + 16.0;
        if subtitle_left < content_right {
            toolbar::draw_text(
                frame,
                ui_font,
                device(SMALL_SIZE),
                device(subtitle_left),
                device(baseline),
                device(if show_hint {
                    hint_left - 16.0
                } else {
                    content_right
                }),
                palette.text_muted,
                &subtitle,
            );
        }
        if show_hint {
            toolbar::draw_text(
                frame,
                ui_font,
                device(SMALL_SIZE),
                device(hint_left),
                device(baseline),
                device(content_right),
                palette.text_muted,
                hint,
            );
        }
    }
}

/// Column positions of the Performance timeline, in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
struct TimelineGeometry {
    /// Left edge of the category swatch and event label.
    label_left: f32,
    /// Left edge of the duration column.
    duration_left: f32,
    /// Left edge of the bar area, where time zero is drawn.
    timeline_left: f32,
    /// Right edge of the bar area, where the end of the span is drawn.
    timeline_right: f32,
}

impl TimelineGeometry {
    /// Splits the panel `bounds` into label, duration, and bar columns. The
    /// label column takes a third of the width, capped so the bars keep
    /// most of a wide panel.
    fn new(bounds: Rect) -> Self {
        let label_left = bounds.left() + 14.0;
        let label_width = (bounds.width() * 0.33).clamp(120.0, 300.0);
        let duration_left = label_left + label_width;
        let timeline_left = duration_left + 76.0;
        let timeline_right = (bounds.right() - SCROLLBAR_GUTTER - 8.0).max(timeline_left);
        Self {
            label_left,
            duration_left,
            timeline_left,
            timeline_right,
        }
    }

    /// The `(left, width)` of a bar at `(start, width)` fractions of the
    /// span. Bars are at least [`MIN_BAR`] wide so instant events stay
    /// visible, and never extend past the bar area. `None` when the area
    /// has no room.
    fn bar(&self, (start, width): (f64, f64)) -> Option<(f32, f32)> {
        let area = self.timeline_right - self.timeline_left;
        if area < MIN_BAR {
            return None;
        }
        let width = (width as f32 * area).max(MIN_BAR);
        let left = (self.timeline_left + start as f32 * area).min(self.timeline_right - width);
        Some((left, width))
    }
}

/// Formats fractional milliseconds for the timeline: tenths below 100 ms,
/// whole milliseconds below 10 s, then seconds.
fn format_ms(ms: f64) -> String {
    if ms < 100.0 {
        format!("{ms:.1} ms")
    } else if ms < 10_000.0 {
        format!("{ms:.0} ms")
    } else {
        format!("{:.1} s", ms / 1000.0)
    }
}

/// The bar and swatch color for `category`. The hues are spread apart so
/// they read in both the light and dark themes.
fn category_color(category: EventCategory) -> Color {
    let rgba = toolbar::rgba;
    match category {
        EventCategory::Network => rgba(0x3b, 0x82, 0xf6, 255),
        EventCategory::Parse => rgba(0x14, 0xb8, 0xa6, 255),
        EventCategory::Style => rgba(0xa8, 0x55, 0xf7, 255),
        EventCategory::Layout => rgba(0xec, 0x48, 0x99, 255),
        EventCategory::Paint => rgba(0x22, 0xc5, 0x5e, 255),
        EventCategory::Script => rgba(0xf5, 0x9e, 0x0b, 255),
    }
}

/// Gap in logical pixels between the panel and the window edges, matching the
/// page card's inset.
const INSET: f32 = 8.0;
/// Header strip height in logical pixels.
const HEADER: f32 = 36.0;
const SUBHEADER: f32 = 28.0;
/// Element row height in logical pixels.
const ROW: f32 = 20.0;
/// Horizontal step per tree depth in logical pixels.
const INDENT: f32 = 16.0;
/// Vertical padding above and below the tree in logical pixels.
const TREE_PAD: f32 = 6.0;
/// Status footer height in logical pixels, shown only with a message.
const FOOTER: f32 = 26.0;
/// Width reserved on the right for the scrollbar, in logical pixels.
const SCROLLBAR_GUTTER: f32 = 14.0;
const TITLE_SIZE: f32 = 13.0;
const SMALL_SIZE: f32 = 12.0;
const TREE_SIZE: f32 = 12.5;
/// Intervals the Performance time axis is divided into.
const AXIS_TICKS: u32 = 4;
/// Narrowest Performance bar in logical pixels, so instant events show.
const MIN_BAR: f32 = 2.0;

/// Panel-specific colors layered on top of the shared chrome palette.
struct Colors {
    background: Color,
    header: Color,
    border: Color,
    separator: Color,
    row_hover: Color,
    guide: Color,
    scrollbar: Color,
    tag: Color,
    punctuation: Color,
}

impl Colors {
    fn new(dark: bool) -> Self {
        let rgba = toolbar::rgba;
        if dark {
            let palette = toolbar::palette(dark);
            Self {
                background: palette.panel,
                header: palette.frame_top,
                border: palette.panel_border,
                separator: rgba(255, 255, 255, 18),
                row_hover: rgba(255, 255, 255, 12),
                guide: rgba(255, 255, 255, 16),
                scrollbar: rgba(255, 255, 255, 60),
                tag: rgba(0x6c, 0xb8, 0xf0, 255),
                punctuation: palette.text_muted,
            }
        } else {
            Self {
                background: rgba(255, 255, 255, 255),
                header: rgba(0xf6, 0xf7, 0xf9, 255),
                border: rgba(0xd6, 0xd9, 0xdf, 255),
                separator: rgba(15, 23, 42, 22),
                row_hover: rgba(0x00, 0x6e, 0xb6, 16),
                guide: rgba(15, 23, 42, 18),
                scrollbar: rgba(15, 23, 42, 70),
                tag: rgba(0x88, 0x12, 0x80, 255),
                punctuation: rgba(0x8a, 0x90, 0x9a, 255),
            }
        }
    }
}

/// A rectangle with square top corners and `radius`-rounded bottom corners.
fn docked_rect(rect: Rect, radius: f32) -> Option<Path> {
    let (x, y, w, h) = (rect.x(), rect.y(), rect.width(), rect.height());
    let r = radius.min(w / 2.0).min(h);
    let k = r * 0.4477;
    let mut builder = PathBuilder::new();
    builder.move_to(x, y);
    builder.line_to(x + w, y);
    builder.line_to(x + w, y + h - r);
    builder.cubic_to(x + w, y + h - k, x + w - k, y + h, x + w - r, y + h);
    builder.line_to(x + r, y + h);
    builder.cubic_to(x + k, y + h, x, y + h - k, x, y + h - r);
    builder.close();
    builder.finish()
}

/// Fills a one-logical-pixel horizontal rule whose top edge is `y`.
fn hairline(frame: &mut Pixmap, left: f32, right: f32, y: f32, color: Color, transform: Transform) {
    if let Some(rect) = Rect::from_ltrb(left, y, right, y + 1.0) {
        toolbar::fill(frame, &PathBuilder::from_rect(rect), color, transform);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narrow_docks_offer_readable_tab_selection_and_restore_full_row_when_widened() {
        let mut panel = ElementsPanel::new(None);
        panel.resize(320.0, 600.0);
        assert!(panel.compact_tabs());
        assert_eq!(panel.tab_rects().count(), 1);
        let rect = panel.tab_rects().next().unwrap().1;
        assert!(rect.width() >= 220.0);
        let center = Some(panel.tab_center(DockTab::Elements));
        assert!(panel.dock_mouse(center, true));
        assert!(panel.tab_menu_open);
        assert_eq!(panel.tab_choices().len(), 5);
        assert!(panel.dismiss_menu());
        panel.dock_mouse(center, true);
        assert!(panel.dock_mouse(Some((0.0, 0.0)), true));
        assert!(!panel.tab_menu_open);
        assert_eq!(panel.tab(), DockTab::Elements);
        panel.resize(1000.0, 600.0);
        assert!(!panel.compact_tabs());
        assert_eq!(panel.tab_rects().count(), 5);
    }

    #[test]
    fn positioning_dropdown_shares_header_and_dismisses_without_changing_dock() {
        let mut panel = ElementsPanel::new(None);
        panel.resize(800.0, 600.0);
        let button = panel.dock_button().unwrap();
        let cursor = Some(((button.x() + 12.0) as f64, (button.y() + 12.0) as f64));
        for (_, tab) in panel.tab_rects() {
            assert!(tab.right() < button.left());
            assert!(tab.top() <= button.top() && tab.bottom() >= button.bottom());
        }
        assert!(panel.dock_controls().is_empty());
        assert!(panel.dock_mouse(cursor, true));
        assert_eq!(panel.dock_controls().len(), 4);
        assert!(panel.dismiss_menu());
        assert!(panel.dock_controls().is_empty());
        panel.dock_mouse(cursor, true);
        assert!(panel.dock_mouse(Some((0.0, 0.0)), true));
        assert!(panel.dock_controls().is_empty());
        assert_eq!(panel.dock, DockPosition::Bottom);
        panel.dock_mouse(cursor, true);
        panel.dock_mouse(cursor, true);
        assert!(panel.dock_controls().is_empty());
    }

    #[test]
    fn dock_controls_and_dragging_work_on_every_edge() {
        let mut panel = ElementsPanel::new(Some(&"<p>row</p>".repeat(100)));
        panel.resize(1000.0, 800.0);
        assert_eq!(panel.dock, DockPosition::Bottom);
        for dock in [
            DockPosition::Left,
            DockPosition::Right,
            DockPosition::Top,
            DockPosition::Bottom,
        ] {
            let button = panel.dock_button().unwrap();
            assert!(panel.dock_mouse(
                Some(((button.x() + 12.0) as f64, (button.y() + 12.0) as f64)),
                true
            ));
            let (_, control) = panel
                .dock_controls()
                .into_iter()
                .find(|(d, _)| *d == dock)
                .unwrap();
            let cursor = Some(((control.x() + 12.0) as f64, (control.y() + 12.0) as f64));
            assert!(panel.dock_mouse(cursor, true));
            panel.dock_mouse(cursor, false);
            let b = panel.bounds.unwrap();
            let edge = match dock {
                DockPosition::Left => (b.right(), b.top() + 100.0),
                DockPosition::Right => (b.left(), b.top() + 100.0),
                DockPosition::Top => (b.left() + 100.0, b.bottom()),
                DockPosition::Bottom => (b.left() + 100.0, b.top()),
            };
            assert!(panel.dock_mouse(Some((edge.0 as f64, edge.1 as f64)), true));
            assert!(panel.drag_to(500.0, 400.0));
            assert_ne!(panel.bounds, Some(b));
            assert!(panel.dock_mouse(None, false));
            assert!(!panel.drag_to(0.0, 0.0));
            assert_eq!(
                panel.tab_rects().count(),
                if panel.compact_tabs() {
                    1
                } else {
                    DockTab::ALL.len()
                }
            );
            for point in [(-1000.0, -1000.0), (2000.0, 2000.0)] {
                panel.dragging = true;
                panel.drag_to(point.0, point.1);
                let b = panel.bounds.unwrap();
                assert!(b.left() >= 8.0 && b.top() >= toolbar::PAGE_TOP as f32);
                assert!(b.right() <= 992.0 && b.bottom() <= 792.0);
                panel.dock_mouse(None, false);
            }
            panel.resize(240.0, 180.0);
            if let Some(b) = panel.bounds {
                assert!(b.right() <= 232.0 && b.bottom() <= 172.0);
            }
            panel.resize(1000.0, 800.0);
        }
    }

    #[test]
    fn parses_real_element_relationships_without_inventing_wrappers() {
        let panel = ElementsPanel::new(Some(
            "<html><head><title>T</title></head><body><main><p>Hello</p></main></body></html>",
        ));
        assert_eq!(
            panel
                .rows
                .iter()
                .map(|row| (row.depth, row.label.as_str()))
                .collect::<Vec<_>>(),
            [
                (0, "<html>"),
                (1, "<head>"),
                (2, "<title>"),
                (1, "<body>"),
                (2, "<main>"),
                (3, "<p>")
            ]
        );
        let fragment = ElementsPanel::new(Some("<p>Only this element</p>"));
        assert_eq!(
            fragment
                .rows
                .iter()
                .map(|row| (row.depth, row.label.as_str()))
                .collect::<Vec<_>>(),
            [(0, "<p>")]
        );
        assert!(ElementsPanel::new(None).message.is_some());
        assert!(ElementsPanel::new(Some("")).rows.is_empty());
    }

    #[test]
    fn scrolling_and_resizing_keep_the_panel_and_close_button_visible() {
        let mut panel = ElementsPanel::new(Some(&"<p>row</p>".repeat(100)));
        for (width, height) in [(800.0, 600.0), (420.0, 280.0), (1200.0, 900.0)] {
            panel.resize(width, height);
            let bounds = panel.bounds.unwrap();
            assert!(bounds.top() > 60.0 && bounds.bottom() <= height as f32);
            assert!(bounds.right() <= width as f32);
            let close = panel.close_rect().unwrap();
            assert!(panel.close_at(Some((
                f64::from(close.left() + 1.0),
                f64::from(close.top() + 1.0)
            ))));
            panel.key(&winit::keyboard::NamedKey::End);
            assert_eq!(panel.offset, panel.max_offset());
            panel.key(&winit::keyboard::NamedKey::Home);
            for _ in 0..4 {
                panel.scroll(0.25);
            }
            assert_eq!(panel.offset, 1);
        }
    }

    fn performance_panel(events: u64) -> ElementsPanel {
        use devtools::performance::TimelineEvent;
        use std::time::{Duration, Instant};
        let origin = Instant::now();
        let mut log = PerformanceLog::new();
        for index in 0..events {
            log.record(TimelineEvent::new(
                EventCategory::ALL[index as usize % EventCategory::ALL.len()],
                format!("event {index}"),
                origin + Duration::from_millis(index * 10),
                Duration::from_millis(10),
            ));
        }
        let mut panel = ElementsPanel::new(Some("<p>x</p>"));
        panel.set_tab(DockTab::Performance);
        panel.set_performance(log);
        panel
    }

    #[test]
    fn performance_tab_scrolls_to_its_last_event_below_the_time_axis() {
        let mut panel = performance_panel(50);
        panel.resize(800.0, 600.0);
        assert!(panel.visible > 1);
        panel.key(&winit::keyboard::NamedKey::End);
        assert_eq!(panel.offset + panel.page_rows(), 50);
        panel.clear_active();
        assert!(panel.performance.entries().is_empty());
        assert_eq!(panel.offset, 0);
        assert_eq!(panel.tab_label(DockTab::Performance), "Performance (0)");
    }

    #[test]
    fn timeline_bars_follow_the_span_and_stay_inside_the_bar_area() {
        let geometry = TimelineGeometry::new(Rect::from_xywh(0.0, 0.0, 900.0, 300.0).unwrap());
        assert!(geometry.label_left < geometry.duration_left);
        assert!(geometry.duration_left < geometry.timeline_left);
        assert!(geometry.timeline_left < geometry.timeline_right);
        let area = geometry.timeline_right - geometry.timeline_left;
        assert_eq!(
            geometry.bar((0.0, 1.0)),
            Some((geometry.timeline_left, area))
        );
        let (left, width) = geometry.bar((0.5, 0.25)).unwrap();
        assert!((left - (geometry.timeline_left + area / 2.0)).abs() < 0.01);
        assert!((width - area / 4.0).abs() < 0.01);
        // A zero-length event at the very end is still drawn, inside the area.
        let (left, width) = geometry.bar((1.0, 0.0)).unwrap();
        assert_eq!(width, MIN_BAR);
        assert!(left + width <= geometry.timeline_right);
        assert_eq!(format_ms(3.25), "3.2 ms");
        assert_eq!(format_ms(320.4), "320 ms");
        assert_eq!(format_ms(12_500.0), "12.5 s");
    }

    #[test]
    fn performance_tab_draws_timeline_rows() {
        let mut frame = Pixmap::new(800, 600).unwrap();
        let before = frame.clone();
        let mut panel = performance_panel(3);
        panel.draw(&mut frame, 1.0, true, None, None, None);
        let bounds = panel.bounds.unwrap();
        let geometry = TimelineGeometry::new(bounds);
        // The first event spans the first third of the timeline; sample the
        // middle of its bar in the first row.
        let (left, width) = geometry
            .bar(
                panel
                    .performance
                    .bar_fraction(&panel.performance.entries()[0]),
            )
            .unwrap();
        let x = (left + width / 2.0) as u32;
        let y = (bounds.top() + HEADER + TREE_PAD + ROW + ROW / 2.0) as u32;
        let pixel = frame.pixel(x, y).unwrap();
        let network = category_color(EventCategory::Network).to_color_u8();
        assert_eq!(
            (pixel.red(), pixel.green(), pixel.blue()),
            (network.red(), network.green(), network.blue())
        );
        assert_ne!(frame.data(), before.data());
    }

    fn network_panel() -> ElementsPanel {
        use devtools::network::{RequestEntry, ResourceType};
        let mut log = NetworkLog::new();
        log.record(RequestEntry::new(
            "https://a.test/z.js",
            Some(200),
            ResourceType::Script,
            9,
        ));
        log.record(RequestEntry::new(
            "https://a.test/",
            Some(200),
            ResourceType::Document,
            3,
        ));
        let mut panel = ElementsPanel::new(Some("<p>x</p>"));
        panel.set_network(log);
        panel.set_tab(DockTab::Network);
        panel.resize(800.0, 600.0);
        panel
    }

    #[test]
    fn clicking_a_network_heading_sorts_and_right_click_offers_columns() {
        use network_table::{NetworkColumn, SortDirection};
        let mut panel = network_panel();
        let table = panel.network_table().unwrap();
        let name_heading = Some((40.0, f64::from(table.top() + 6.0)));
        assert!(panel.click(name_heading));
        assert_eq!(
            panel.network_view.sort(),
            Some((NetworkColumn::Name, SortDirection::Ascending))
        );
        assert_eq!(panel.network_view.order(&panel.network), [1, 0]);
        let first_row = Some((40.0, f64::from(table.top() + network_table::HEADING + 5.0)));
        assert!(!panel.click(first_row), "rows do not change the sort");

        // Right-click opens the column menu; choosing Type hides it.
        assert!(panel.context_click(first_row));
        let type_item = (0..400)
            .map(|y| Some((50.0, f64::from(table.top()) + f64::from(y) / 2.0)))
            .find(|cursor| panel.network_view.menu_item_at(*cursor) == Some(NetworkColumn::Type))
            .expect("the menu lists Type");
        assert!(panel.click(type_item));
        assert!(!panel.network_view.is_visible(NetworkColumn::Type));
        assert!(!panel.network_view.menu_open());

        // Escape and tab switches close the menu; other tabs have none.
        panel.context_click(first_row);
        assert!(panel.dismiss_menu());
        panel.context_click(first_row);
        panel.set_tab(DockTab::Console);
        assert!(!panel.network_view.menu_open());
        assert!(!panel.context_click(first_row));
    }

    #[test]
    fn network_rows_start_below_the_heading_row() {
        let panel = network_panel();
        let table = panel.network_table().unwrap();
        let rows_top = table.top() + network_table::HEADING;
        assert!(rows_top >= table.top() + ROW, "the heading has its own row");
        let last_row_bottom = rows_top + panel.page_rows() as f32 * ROW;
        assert!(last_row_bottom <= table.bottom());
    }

    #[test]
    fn every_tab_draws_its_header_strip_in_the_ui_font() {
        // The strip must not change when only the monospace font changes.
        let ui = crate::toolbar::load_ui_font([
            "/System/Library/Fonts/SFNS.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "C:/Windows/Fonts/segoeui.ttf",
        ]);
        let mono = crate::page_source::load_font();
        let (Some(ui), Some(mono)) = (ui, mono) else {
            eprintln!("skipping: system fonts unavailable");
            return;
        };
        for tab in DockTab::ALL {
            let strip = |mono_font: &FontVec| {
                let mut frame = Pixmap::new(900, 600).unwrap();
                let mut panel = network_panel();
                panel.set_tab(tab);
                panel.draw(&mut frame, 1.0, true, None, Some(&ui), Some(mono_font));
                let bounds = panel.bounds.unwrap();
                let (top, bottom) = (bounds.top() as usize, (bounds.top() + HEADER) as usize);
                frame.data()[top * 900 * 4..bottom * 900 * 4].to_vec()
            };
            assert!(
                strip(&mono) == strip(&ui),
                "{tab:?} header uses the mono font"
            );
        }
    }

    #[test]
    fn loading_a_new_document_keeps_the_tab_and_network_view() {
        use network_table::NetworkColumn;
        let mut panel = network_panel();
        panel.network_view.click_heading(NetworkColumn::Time);
        panel.network_view.toggle(NetworkColumn::Type);
        panel.offset = 1;
        panel.load_document(Some("<main><section></section></main>"));
        assert_eq!(panel.tab(), DockTab::Network);
        assert!(panel.network_view.sort().is_some());
        assert!(!panel.network_view.is_visible(NetworkColumn::Type));
        assert_eq!(panel.offset, 0);
        assert!(panel.shows_element("section"));
        assert!(!panel.shows_element("p"));
        assert_eq!(
            *panel.compat.state(),
            crate::compat_panel::CompatState::Idle
        );
        panel.load_document(None);
        assert!(panel.rows.is_empty() && panel.message.is_some());
    }

    #[test]
    fn drawing_leaves_upper_webpage_pixels_untouched_at_each_scale() {
        for scale in [1.0, 2.0] {
            let mut frame = Pixmap::new((800.0 * scale) as u32, (600.0 * scale) as u32).unwrap();
            frame.fill(Color::from_rgba8(180, 20, 40, 255));
            let before = frame.clone();
            let mut panel = ElementsPanel::new(Some("<body><p>Test</p></body>"));
            panel.draw(&mut frame, scale, false, None, None, None);
            let top = (f64::from(panel.bounds.unwrap().top()) * scale) as usize;
            let preserved = top * frame.width() as usize * 4;
            assert_eq!(&frame.data()[..preserved], &before.data()[..preserved]);
            assert_ne!(frame.data(), before.data());
        }
    }
}
