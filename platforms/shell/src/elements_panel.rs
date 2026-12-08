//! The resizable DevTools dock: a small read-only Elements tree derived from
//! loaded HTML (not the live JS DOM), the Compatibility audit from
//! [`crate::compat_panel`], the Network and Console session logs, the
//! Performance timeline, and the Storage inspector from
//! [`crate::storage_panel`].

use ab_glyph::FontVec;
use tiny_skia::{Color, FillRule, Mask, Path, PathBuilder, Pixmap, PixmapPaint, Rect, Transform};

use crate::compat_panel::CompatView;
use crate::storage_panel::StoragePanel;
use network_table::NetworkView;

mod network_table;
use crate::toolbar;
use devtools::elements::{details::ElementDetails, inspect::InspectController, tree::ElementTree};
use devtools::network::NetworkLog;
use devtools::performance::{EventCategory, PerformanceLog};
use devtools::{Console, Level};

type LayoutModel = ([f32; 2], [f32; 4], [f32; 4], [f32; 4]);

/// The dock's tabs, in header order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DockTab {
    Elements,
    Compatibility,
    Network,
    Performance,
    /// Cookies, Local/Session Storage, and (marked unavailable) Cache
    /// Storage and IndexedDB of the live page; see [`StoragePanel`].
    Storage,
    Console,
}

impl DockTab {
    const ALL: [Self; 6] = [
        Self::Elements,
        Self::Compatibility,
        Self::Network,
        Self::Performance,
        Self::Storage,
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
            Self::Storage => 84.0,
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
    rows: Vec<(usize, String)>,
    row_nodes: Vec<html::NodeID>,
    element_tree: Option<ElementTree>,
    inspect: InspectController,
    details: Option<ElementDetails>,
    layout_info: Option<LayoutInfo>,
    inspected_node: Option<html::NodeID>,
    details_tab: ElementDetailsTab,
    message: Option<&'static str>,
    offset: usize,
    visible: usize,
    wheel_remainder: f64,
    layout_offset: usize,
    layout_wheel_remainder: f64,
    /// First CSS property row shown in the Styles pane.
    styles_offset: usize,
    styles_wheel_remainder: f64,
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
    console_prompt: String,
    pub(crate) performance: PerformanceLog,
    /// The Storage tab's view state. The app fills it with snapshots of the
    /// live page and performs the intents it returns.
    pub(crate) storage: StoragePanel,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ElementDetailsTab {
    #[default]
    Styles,
    Computed,
}

#[derive(Clone, Debug, PartialEq)]
struct LayoutInfo {
    size: [f32; 2],
    margins: [f32; 4],
    paddings: [f32; 4],
    borders: [f32; 4],
    position: Option<[f32; 2]>,
    layout_properties: Vec<(String, String)>,
}

impl LayoutInfo {
    fn content_size(&self) -> [f32; 2] {
        [
            (self.size[0]
                - self.borders[1]
                - self.borders[3]
                - self.paddings[1]
                - self.paddings[3])
                .max(0.0),
            (self.size[1]
                - self.borders[0]
                - self.borders[2]
                - self.paddings[0]
                - self.paddings[2])
                .max(0.0),
        ]
    }
}

impl ElementsPanel {
    /// Parses only the loaded HTML snapshot. No network requests or scripts run.
    pub(crate) fn new(html: Option<&str>) -> Self {
        let mut panel = Self {
            rows: Vec::new(),
            row_nodes: Vec::new(),
            element_tree: None,
            inspect: InspectController::new(),
            details: None,
            layout_info: None,
            inspected_node: None,
            details_tab: ElementDetailsTab::Styles,
            message: None,
            offset: 0,
            visible: 0,
            wheel_remainder: 0.0,
            layout_offset: 0,
            layout_wheel_remainder: 0.0,
            styles_offset: 0,
            styles_wheel_remainder: 0.0,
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
            console_prompt: String::new(),
            performance: PerformanceLog::new(),
            storage: StoragePanel::default(),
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
        self.row_nodes.clear();
        self.element_tree = None;
        self.inspect = InspectController::new();
        self.details = None;
        self.layout_info = None;
        self.inspected_node = None;
        self.message = None;
        self.offset = 0;
        self.wheel_remainder = 0.0;
        self.layout_offset = 0;
        self.layout_wheel_remainder = 0.0;
        self.styles_offset = 0;
        self.styles_wheel_remainder = 0.0;
        self.compat = CompatView::new();
        self.network_view.close_menu();
        // The next `draw` resizes, re-fitting rows around any new footer.
        self.parse_rows(html);
    }

    pub(crate) fn selected_element(&self) -> Option<html::NodeID> {
        self.inspect.selected()
    }

    pub(crate) fn highlighted_element(&self) -> Option<html::NodeID> {
        self.inspect.highlighted_node()
    }

    pub(crate) fn inspect_enabled(&self) -> bool {
        self.inspect.is_inspect_enabled()
    }

    pub(crate) fn toggle_inspect(&mut self) {
        self.inspect.toggle_inspect();
    }

    pub(crate) fn set_page_hovered(&mut self, node: Option<html::NodeID>) -> bool {
        self.inspect.set_page_hovered(node)
    }

    pub(crate) fn hover_tree_at(&mut self, cursor: Option<(f64, f64)>) -> Option<html::NodeID> {
        let node = self.tree_row_node_at(cursor);
        self.inspect.set_tree_hovered(node);
        node
    }

    pub(crate) fn tree_row_node_at(&self, cursor: Option<(f64, f64)>) -> Option<html::NodeID> {
        self.row_at(cursor)
            .and_then(|row| self.row_nodes.get(self.offset + row).copied())
    }

    pub(crate) fn select_element(&mut self, node: Option<html::NodeID>) {
        self.inspected_node = None;
        if let Some(node) = node
            && let Some(tree) = &mut self.element_tree
        {
            tree.select(node);
            self.rebuild_element_rows();
        }
        self.inspect.set_selected(node);
    }

    pub(crate) fn select_inspected_element(&mut self, node: Option<html::NodeID>) {
        self.select_element(node);
        self.inspected_node = node;
        if let Some(node) = node
            && let Some(index) = self
                .row_nodes
                .iter()
                .position(|candidate| *candidate == node)
        {
            let page = self.page_rows().max(1);
            self.offset = index.saturating_sub(page / 2).min(self.max_offset());
            self.wheel_remainder = 0.0;
        }
    }

    pub(crate) fn double_click(&mut self, cursor: Option<(f64, f64)>) -> bool {
        let Some(node_id) = self.tree_row_node_at(cursor) else {
            return false;
        };
        if let Some(tree) = &mut self.element_tree
            && tree.row(node_id).is_some_and(|row| row.has_children)
        {
            tree.toggle_collapsed(node_id);
            self.rebuild_element_rows();
            return true;
        }
        false
    }

    /// Shows `details` in the Styles pane. Selecting a different element
    /// scrolls its CSS properties back to the top; refreshing the same
    /// element keeps the scroll position.
    pub(crate) fn set_element_details(&mut self, details: Option<ElementDetails>) {
        let same_node = matches!(
            (&self.details, &details),
            (Some(old), Some(new)) if old.node == new.node
        );
        self.details = details;
        if same_node {
            self.styles_offset = self.styles_offset.min(self.styles_max_offset());
        } else {
            self.styles_offset = 0;
            self.styles_wheel_remainder = 0.0;
        }
    }

    pub(crate) fn set_layout_info(
        &mut self,
        model: Option<LayoutModel>,
        position: Option<[f32; 2]>,
    ) {
        let layout_properties = self
            .details
            .as_ref()
            .map(|details| {
                details
                    .computed_styles
                    .iter()
                    .filter(|property| {
                        property.name == "display"
                            || property.name.starts_with("flex-")
                            || property.name.starts_with("grid-")
                    })
                    .map(|property| (property.name.clone(), property.value.clone()))
                    .collect()
            })
            .unwrap_or_default();
        self.layout_info = model.map(|(size, margins, paddings, borders)| LayoutInfo {
            size,
            margins,
            paddings,
            borders,
            position,
            layout_properties,
        });
    }

    pub(crate) fn page_inspection_active_at(&self, cursor: Option<(f64, f64)>) -> bool {
        self.inspect.is_inspect_enabled() && !self.contains(cursor)
    }

    fn rebuild_element_rows(&mut self) {
        self.rows.clear();
        self.row_nodes.clear();
        if let Some(tree) = &self.element_tree {
            self.rows = tree
                .rows()
                .iter()
                .map(|row| (row.depth, row.label()))
                .collect();
            self.row_nodes = tree.rows().iter().map(|row| row.node).collect();
        }
        self.offset = self.offset.min(self.max_offset());
        self.layout_offset = self.layout_offset.min(self.layout_max_offset());
    }

    /// Fills the Elements rows from `html`, or sets the status message
    /// explaining why there are none.
    fn parse_rows(&mut self, html: Option<&str>) {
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
        let mut tree = ElementTree::new(document);
        if let Some(body) = tree
            .rows()
            .iter()
            .find(|row| row.tag_name == "body")
            .map(|row| row.node)
        {
            tree.select(body);
            self.inspect.set_selected(Some(body));
        }
        self.rows = tree
            .rows()
            .iter()
            .map(|row| (row.depth, row.label()))
            .collect();
        self.row_nodes = tree.rows().iter().map(|row| row.node).collect();
        self.element_tree = Some(tree);
        if self.rows.len() >= devtools::elements::tree::MAX_TREE_ROWS {
            self.message = Some("Element list limited to 20,000 entries");
        }
        if self.rows.is_empty() {
            self.message = Some("No HTML elements found in the loaded snapshot");
        }
    }

    /// Whether the Elements tree lists a `<name>` element.
    #[cfg(test)]
    pub(crate) fn shows_element(&self, name: &str) -> bool {
        let tag = format!("<{name}>");
        self.rows.iter().any(|(_, row)| *row == tag)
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
        let element_header = if self.tab == DockTab::Elements {
            SUBHEADER
        } else {
            0.0
        };
        let tree = dock_height - f64::from(HEADER + element_header + 2.0 * TREE_PAD + footer);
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
        if tab != DockTab::Storage {
            self.storage.blur();
        }
        self.tab = tab;
        self.tab_menu_open = false;
        self.network_view.close_menu();
        self.compat.close_preview();
        self.offset = self.offset.min(self.max_offset());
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
        if self.tab == DockTab::Elements {
            return self.click_elements(cursor);
        }
        if self.tab == DockTab::Network
            && let Some(table) = self.network_table()
            && let Some(column) = self.network_view.heading_at(table, cursor)
        {
            self.network_view.click_heading(column);
            return true;
        }
        if self.tab == DockTab::Network
            && let Some(table) = self.network_table()
            && let Some(list) = self.network_view.list_rect(table)
            && let Some(row) = self.network_view.row_at(list, cursor)
        {
            let index = self
                .network_view
                .order(&self.network)
                .get(self.offset + row)
                .copied()
                .unwrap_or(usize::MAX);
            if index < self.network.entries().len() {
                self.network_view.select(Some(index));
                return true;
            }
        }
        false
    }

    fn click_elements(&mut self, cursor: Option<(f64, f64)>) -> bool {
        let Some(bounds) = self.bounds else {
            return false;
        };
        let Some((x, y)) = cursor else { return false };
        let top = bounds.top() + HEADER;
        let (tree_pane, styles, layout) = Self::element_panes(bounds);
        if Self::in_rect(Self::hover_inspect_rect(tree_pane), cursor) {
            self.toggle_inspect();
            return true;
        }
        let tabs_y0 = f64::from(top);
        let tabs_y1 = tabs_y0 + f64::from(SUBHEADER);
        if y >= tabs_y0 && y < tabs_y1 && x >= f64::from(styles.left()) {
            let left = f64::from(styles.left() + 8.0);
            if x >= f64::from(layout.left()) {
                return true;
            }
            self.details_tab = if x < left + 92.0 {
                ElementDetailsTab::Styles
            } else {
                ElementDetailsTab::Computed
            };
            return true;
        }
        let Some(row_index) = self.row_at(cursor) else {
            return false;
        };
        let index = self.offset + row_index;
        let Some(node_id) = self.row_nodes.get(index).copied() else {
            return false;
        };
        let collapsible = self
            .element_tree
            .as_ref()
            .and_then(|tree| tree.row(node_id))
            .is_some_and(|row| row.has_children);
        self.select_inspected_element(Some(node_id));
        if collapsible {
            if let Some(tree) = &mut self.element_tree {
                tree.toggle_collapsed(node_id);
            }
            self.rebuild_element_rows();
        }
        true
    }

    fn element_panes(bounds: Rect) -> (Rect, Rect, Rect) {
        let left_width = (bounds.width() * 0.36)
            .clamp(220.0, 440.0)
            .min(bounds.width() * 0.55);
        let details_width = bounds.width() - left_width;
        let center_width = details_width * 0.50;
        let top = bounds.top() + HEADER;
        let bottom = bounds.bottom();
        (
            Rect::from_ltrb(bounds.left(), top, bounds.left() + left_width, bottom).unwrap(),
            Rect::from_ltrb(
                bounds.left() + left_width,
                top,
                bounds.left() + left_width + center_width,
                bottom,
            )
            .unwrap(),
            Rect::from_ltrb(
                bounds.left() + left_width + center_width,
                top,
                bounds.right(),
                bottom,
            )
            .unwrap(),
        )
    }

    fn hover_inspect_rect(tree_pane: Rect) -> Option<Rect> {
        Rect::from_xywh(tree_pane.left() + 8.0, tree_pane.top() + 3.0, 132.0, 24.0)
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
        if self
            .network_view
            .selected()
            .is_some_and(|index| index >= self.network.entries().len())
        {
            self.network_view.select(None);
        }
        self.offset = self.offset.min(self.max_offset());
    }

    pub(crate) fn set_console(&mut self, console: Console) {
        self.console = console;
        self.offset = self.offset.min(self.max_offset());
    }

    pub(crate) fn set_console_prompt(&mut self, prompt: String) {
        self.console_prompt = prompt;
    }

    pub(crate) fn set_performance(&mut self, performance: PerformanceLog) {
        self.performance = performance;
        self.offset = self.offset.min(self.max_offset());
    }

    pub(crate) fn clear_active(&mut self) {
        match self.tab {
            DockTab::Network => {
                self.network.clear();
                self.network_view.select(None);
            }
            DockTab::Console => self.console.clear(),
            DockTab::Performance => self.performance.clear(),
            // Clearing storage changes the page, so the app performs the
            // panel's clear intent instead.
            DockTab::Elements | DockTab::Compatibility | DockTab::Storage => {}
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
            (DockTab::Storage, _) => "Storage".to_owned(),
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
                self.network_view.list_rect(table).map_or(0, |list| {
                    ((list.height() - network_table::HEADING) / ROW).max(0.0) as usize
                })
            }),
            _ => self.visible,
        }
    }

    /// Top of the first CSS property row in the Styles pane.
    fn styles_list_top(styles_pane: Rect) -> f32 {
        styles_pane.top() + SUBHEADER + TREE_PAD + 34.0 + 22.0
    }

    /// CSS property rows that fit in the Styles pane at once.
    fn styles_page_rows(&self) -> usize {
        let Some(bounds) = self.bounds else {
            return 0;
        };
        let (_, pane, _) = Self::element_panes(bounds);
        ((pane.bottom() - Self::styles_list_top(pane) - TREE_PAD) / STYLE_ROW).max(0.0) as usize
    }

    fn styles_max_offset(&self) -> usize {
        self.details.as_ref().map_or(0, |details| {
            details
                .computed_styles
                .len()
                .saturating_sub(self.styles_page_rows())
        })
    }

    fn layout_max_offset(&self) -> usize {
        let Some(bounds) = self.bounds else {
            return 0;
        };
        let (_, _, pane) = Self::element_panes(bounds);
        let viewport = (pane.height() - SUBHEADER - 24.0).max(0.0);
        let property_rows = self
            .layout_info
            .as_ref()
            .map_or(1, |info| info.layout_properties.len().max(1));
        let content_height = 220.0 + 17.0 + 68.0 + property_rows as f32 * 17.0 + 10.0;
        ((content_height - viewport).max(0.0) / 17.0).ceil() as usize
    }

    fn active_row_count(&self) -> usize {
        match self.tab {
            DockTab::Elements => self.rows.len(),
            DockTab::Compatibility | DockTab::Storage => 0,
            DockTab::Network => self.network.entries().len(),
            DockTab::Performance => self.performance.entries().len(),
            DockTab::Console => self.console.entries().len(),
        }
    }

    /// Scrolls the active tab by `rows` for a wheel event at `cursor`. The
    /// Storage tab scrolls whichever of its tree or table is under the
    /// pointer; other tabs scroll as [`Self::scroll_at`] does.
    pub(crate) fn wheel(&mut self, cursor: Option<(f64, f64)>, rows: f64) {
        if self.tab != DockTab::Storage {
            self.scroll_at(rows, cursor);
            return;
        }
        self.wheel_remainder += rows;
        let whole = self.wheel_remainder.trunc() as isize;
        self.wheel_remainder -= whole as f64;
        if whole != 0 {
            self.storage.scroll(cursor, whole);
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

    /// Scrolls the content under the pointer, including the Styles pane's
    /// CSS properties and the Layout pane's details, which each scroll on
    /// their own.
    pub(crate) fn scroll_at(&mut self, rows: f64, cursor: Option<(f64, f64)>) {
        if self.tab == DockTab::Elements
            && let Some(bounds) = self.bounds
        {
            let (_, styles, layout) = Self::element_panes(bounds);
            if Self::in_rect(Some(styles), cursor) {
                self.styles_wheel_remainder += rows;
                let whole = self.styles_wheel_remainder.trunc() as isize;
                self.styles_wheel_remainder -= whole as f64;
                self.styles_offset = self
                    .styles_offset
                    .saturating_add_signed(whole)
                    .min(self.styles_max_offset());
                return;
            }
            if Self::in_rect(Some(layout), cursor) {
                self.layout_wheel_remainder += rows;
                let whole = self.layout_wheel_remainder.trunc() as isize;
                self.layout_wheel_remainder -= whole as f64;
                self.layout_offset = self
                    .layout_offset
                    .saturating_add_signed(whole)
                    .min(self.layout_max_offset());
                return;
            }
        }
        self.scroll(rows);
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
        let (tree_pane, _, _) = Self::element_panes(bounds);
        if self.tab != DockTab::Elements
            || !Self::in_rect(Some(tree_pane), cursor)
            || x >= f64::from(tree_pane.right() - SCROLLBAR_GUTTER)
        {
            return None;
        }
        let top = f64::from(Self::element_row_rect(tree_pane, 0)?.top());
        let index = ((y - top) / f64::from(ROW)).floor();
        (index >= 0.0
            && (index as usize)
                < self
                    .visible
                    .min(self.rows.len().saturating_sub(self.offset)))
        .then_some(index as usize)
    }

    fn element_row_rect(tree_pane: Rect, row: usize) -> Option<Rect> {
        Rect::from_xywh(
            tree_pane.left(),
            tree_pane.top() + SUBHEADER + TREE_PAD + row as f32 * ROW,
            tree_pane.width(),
            ROW,
        )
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
        if self.tab == DockTab::Storage {
            // Leave the rounded bottom corners to the dock body.
            if let Some(body) = Rect::from_ltrb(
                bounds.left(),
                bounds.top() + HEADER,
                bounds.right(),
                bounds.bottom() - TREE_PAD,
            ) && body.width() > 1.0
                && body.height() > 1.0
            {
                self.storage
                    .draw(frame, scale, dark, body, cursor, header_font);
            }
            if let Some(font) = header_font {
                self.draw_header(frame, s, dark, cursor, font);
            }
            return;
        }
        if self.tab == DockTab::Performance {
            let body_top = bounds.top() + HEADER + TREE_PAD;
            self.draw_performance(frame, s, palette, colors, bounds, body_top, header_font);
            if let Some(font) = header_font {
                self.draw_header(frame, s, dark, cursor, font);
            }
            return;
        }

        if self.tab == DockTab::Network {
            if let Some(table) = self.network_table() {
                let list = self.network_view.list_rect(table).unwrap_or(table);
                self.network_view.draw(
                    frame,
                    s,
                    &palette,
                    &colors,
                    list,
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
                let selected = self
                    .network_view
                    .selected()
                    .and_then(|index| self.network.entries().get(index));
                self.network_view.draw_details(
                    frame,
                    s,
                    &palette,
                    &colors,
                    table,
                    selected,
                    header_font,
                );
            }
            if let Some(font) = header_font {
                self.draw_header(frame, s, dark, cursor, font);
            }
            self.network_view
                .draw_menu(frame, s, dark, cursor, header_font);
            return;
        }

        let tree_top = bounds.top() + HEADER + TREE_PAD;
        let footer = if self.message.is_some() && self.tab == DockTab::Elements {
            FOOTER
        } else {
            0.0
        };
        let tree_bottom = bounds.bottom() - footer;
        let rows_shown = self
            .visible
            .saturating_sub(usize::from(self.tab == DockTab::Console))
            .min(self.active_row_count().saturating_sub(self.offset));
        let indent_x = |depth: usize| {
            bounds.left() + 14.0 + (depth as f32 * INDENT).min((bounds.width() - 120.0).max(0.0))
        };

        if self.tab == DockTab::Console {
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

        if self.tab == DockTab::Elements {
            if let Some(ui_font) = ui_font.or(mono_font) {
                self.draw_elements_view(
                    frame,
                    s,
                    palette,
                    colors,
                    bounds,
                    cursor,
                    ui_font,
                    mono_font.unwrap_or(ui_font),
                );
            }
            if let Some(font) = header_font {
                self.draw_header(frame, s, dark, cursor, font);
            }
            return;
        }

        // Indent guides connect each element to its ancestors' columns.
        for (index, (depth, _)) in self
            .rows
            .iter()
            .skip(self.offset)
            .take(rows_shown)
            .enumerate()
        {
            let top = tree_top + index as f32 * ROW;
            for level in 0..*depth {
                let x = indent_x(level) + 4.0;
                if let Some(rect) = Rect::from_xywh(x, top, 1.0, ROW) {
                    toolbar::fill(
                        frame,
                        &PathBuilder::from_rect(rect),
                        colors.guide,
                        transform,
                    );
                }
            }
        }

        // Scrollbar thumb, only when the tree overflows.
        if self.rows.len() > self.visible && self.visible > 0 {
            let track_top = tree_top;
            let track_height = (tree_bottom - TREE_PAD - track_top).max(0.0);
            let thumb_height =
                (track_height * self.visible as f32 / self.rows.len() as f32).max(24.0);
            let progress = self.offset as f32 / self.max_offset().max(1) as f32;
            let thumb_top = track_top + (track_height - thumb_height).max(0.0) * progress;
            if let Some(path) = toolbar::rounded_rect(
                bounds.right() - 9.0,
                thumb_top,
                5.0,
                thumb_height.min(track_height),
                2.5,
            ) {
                toolbar::fill(frame, &path, colors.scrollbar, transform);
            }
        }

        if self.message.is_some() && bounds.height() >= HEADER + footer {
            hairline(
                frame,
                bounds.left(),
                bounds.right(),
                tree_bottom,
                colors.separator,
                transform,
            );
        }

        let Some(ui_font) = ui_font.or(mono_font) else {
            return;
        };
        let mono_font = mono_font.unwrap_or(ui_font);
        let device = |value: f32| value * s;

        self.draw_header(frame, s, dark, cursor, ui_font);

        if let Some(message) = self.message
            && bounds.height() >= HEADER + footer
        {
            toolbar::draw_text(
                frame,
                ui_font,
                device(SMALL_SIZE),
                device(bounds.left() + 14.0),
                device(bounds.bottom() - FOOTER / 2.0 + 4.0),
                device(bounds.right() - 14.0),
                palette.text_muted,
                message,
            );
        }

        // Element rows: `<` and `>` in a muted tone, tag names highlighted.
        let clip = device(bounds.right() - SCROLLBAR_GUTTER);
        for (index, (depth, tag)) in self
            .rows
            .iter()
            .skip(self.offset)
            .take(rows_shown)
            .enumerate()
        {
            let baseline = tree_top + index as f32 * ROW + ROW / 2.0 + 4.0;
            let name = tag.trim_start_matches('<').trim_end_matches('>');
            let mut pen = device(indent_x(*depth) + 12.0);
            for (part, color) in [
                ("<", colors.punctuation),
                (name, colors.tag),
                (">", colors.punctuation),
            ] {
                pen = toolbar::draw_text(
                    frame,
                    mono_font,
                    device(TREE_SIZE),
                    pen,
                    device(baseline),
                    clip,
                    color,
                    part,
                );
            }
        }
    }

    // This renderer keeps the viewport, pointer and font inputs explicit.
    #[allow(clippy::too_many_arguments)]
    fn draw_elements_view(
        &self,
        frame: &mut Pixmap,
        s: f32,
        palette: toolbar::Palette,
        colors: Colors,
        bounds: Rect,
        _cursor: Option<(f64, f64)>,
        ui_font: &FontVec,
        mono_font: &FontVec,
    ) {
        let transform = Transform::from_scale(s, s);
        let device = |value: f32| value * s;
        let (tree_pane, styles_pane, layout_pane) = Self::element_panes(bounds);
        for pane in [tree_pane, styles_pane, layout_pane] {
            hairline(
                frame,
                pane.left(),
                pane.right(),
                pane.top() + SUBHEADER,
                colors.separator,
                transform,
            );
        }
        for x in [styles_pane.left(), layout_pane.left()] {
            hairline_vertical(
                frame,
                x,
                bounds.top() + HEADER,
                bounds.bottom(),
                colors.separator,
                transform,
            );
        }

        if let Some(inspect) = Self::hover_inspect_rect(tree_pane) {
            let hovered = Self::in_rect(Some(inspect), _cursor);
            if let Some(path) = toolbar::rounded_rect(
                inspect.x(),
                inspect.y(),
                inspect.width(),
                inspect.height(),
                5.0,
            ) {
                toolbar::fill(
                    frame,
                    &path,
                    if self.inspect.is_inspect_enabled() {
                        palette.accent
                    } else if hovered {
                        palette.hover
                    } else {
                        palette.field
                    },
                    transform,
                );
                toolbar::stroke(
                    frame,
                    &path,
                    if self.inspect.is_inspect_enabled() {
                        palette.accent
                    } else {
                        palette.field_border
                    },
                    1.0,
                    transform,
                );
            }
            toolbar::draw_text(
                frame,
                ui_font,
                device(16.0),
                device(inspect.left() + 8.0),
                device(inspect.top() + 18.0),
                device(inspect.left() + 26.0),
                if self.inspect.is_inspect_enabled() {
                    palette.on_accent
                } else {
                    palette.text
                },
                "⌖",
            );
            toolbar::draw_text(
                frame,
                ui_font,
                device(11.5),
                device(inspect.left() + 28.0),
                device(inspect.top() + 16.5),
                device(inspect.right() - 8.0),
                if self.inspect.is_inspect_enabled() {
                    palette.on_accent
                } else {
                    palette.text
                },
                "Hover Inspect",
            );
        }
        if let Some(node) = self.inspect.current_node()
            && let Some(row) = self.element_tree.as_ref().and_then(|tree| tree.row(node))
        {
            let label_left = Self::hover_inspect_rect(tree_pane)
                .map_or(tree_pane.left() + 108.0, |rect| rect.right() + 8.0);
            toolbar::draw_text(
                frame,
                ui_font,
                device(SMALL_SIZE),
                device(label_left),
                device(tree_pane.top() + 17.0),
                device(tree_pane.right() - 8.0),
                palette.text_muted,
                &format!("<{}>", row.tag_name),
            );
        }

        for (index, label, tab) in [
            (0, "Styles", ElementDetailsTab::Styles),
            (1, "Computed", ElementDetailsTab::Computed),
        ] {
            let x = styles_pane.left() + 12.0 + [0.0, 92.0][index];
            let active = tab == self.details_tab;
            toolbar::draw_text(
                frame,
                ui_font,
                device(13.0),
                device(x),
                device(styles_pane.top() + 21.0),
                device(x + 94.0),
                if active {
                    palette.accent
                } else {
                    palette.text_muted
                },
                label,
            );
            if active {
                hairline(
                    frame,
                    x,
                    (x + 86.0).min(styles_pane.right()),
                    styles_pane.top() + SUBHEADER - 2.0,
                    palette.accent,
                    transform,
                );
            }
        }

        let row_top = tree_pane.top() + SUBHEADER + TREE_PAD;
        let row_count = self
            .visible
            .min(self.rows.len().saturating_sub(self.offset));
        let selected = self.inspect.selected();
        for (shown, row_index) in (self.offset..self.offset + row_count).enumerate() {
            let (depth, label) = &self.rows[row_index];
            let node = self.row_nodes.get(row_index).copied();
            let top = row_top + shown as f32 * ROW;
            let active = selected == node;
            let hovered = self.inspect.tree_hovered() == node;
            let inspected = self.inspected_node == node;
            if (active || hovered || inspected)
                && let Some(rect) = Self::element_row_rect(tree_pane, shown)
            {
                toolbar::fill(
                    frame,
                    &PathBuilder::from_rect(rect),
                    if inspected {
                        palette.selection
                    } else if active {
                        palette.hover
                    } else {
                        colors.row_hover
                    },
                    transform,
                );
                if inspected {
                    toolbar::stroke(
                        frame,
                        &PathBuilder::from_rect(rect),
                        palette.accent,
                        1.0,
                        transform,
                    );
                }
            }
            let indent =
                tree_pane.left() + 8.0 + (*depth as f32 * INDENT).min(tree_pane.width() - 140.0);
            let row = node.and_then(|node| self.element_tree.as_ref()?.row(node));
            if let Some(row) = row {
                if row.has_children {
                    draw_disclosure(
                        frame,
                        indent,
                        top + ROW * 0.5,
                        row.collapsed,
                        palette.text_muted,
                        transform,
                    );
                }
                let base = indent + 14.0;
                let baseline = top + ROW / 2.0 + 4.0;
                let tag = format!("<{}", row.tag_name);
                let pen = toolbar::draw_text(
                    frame,
                    mono_font,
                    device(TREE_SIZE),
                    device(base),
                    device(baseline),
                    device(tree_pane.right() - 10.0),
                    colors.punctuation,
                    &tag,
                );
                let mut pen = pen;
                for (name, value) in &row.attributes {
                    let text = format!(" {name}=\"{value}\"");
                    pen = toolbar::draw_text(
                        frame,
                        mono_font,
                        device(TREE_SIZE),
                        pen,
                        device(baseline),
                        device(tree_pane.right() - 10.0),
                        palette.text_muted,
                        &text,
                    );
                }
                toolbar::draw_text(
                    frame,
                    mono_font,
                    device(TREE_SIZE),
                    pen,
                    device(baseline),
                    device(tree_pane.right() - 10.0),
                    colors.punctuation,
                    ">",
                );
            } else {
                toolbar::draw_text(
                    frame,
                    mono_font,
                    device(TREE_SIZE),
                    device(indent + 14.0),
                    device(top + ROW / 2.0 + 4.0),
                    device(tree_pane.right() - 10.0),
                    colors.tag,
                    label,
                );
            }
        }
        if self.rows.len() > self.visible && self.visible > 0 {
            let track_height = (tree_pane.bottom() - TREE_PAD - row_top).max(0.0);
            let thumb_height =
                (track_height * self.visible as f32 / self.rows.len() as f32).max(24.0);
            let progress = self.offset as f32 / self.max_offset().max(1) as f32;
            if let Some(path) = toolbar::rounded_rect(
                tree_pane.right() - 8.0,
                row_top + (track_height - thumb_height).max(0.0) * progress,
                4.0,
                thumb_height.min(track_height),
                2.0,
            ) {
                toolbar::fill(frame, &path, colors.scrollbar, transform);
            }
        }

        let style_top = styles_pane.top() + SUBHEADER + TREE_PAD;
        let filter = Rect::from_xywh(
            styles_pane.left() + 8.0,
            style_top,
            styles_pane.width() - 16.0,
            24.0,
        );
        if let Some(filter) = filter {
            toolbar::stroke(
                frame,
                &PathBuilder::from_rect(filter),
                colors.separator,
                1.0,
                transform,
            );
            toolbar::draw_text(
                frame,
                ui_font,
                device(12.0),
                device(filter.left() + 8.0),
                device(filter.top() + 16.0),
                device(filter.right() - 6.0),
                palette.text_muted,
                "Filter styles",
            );
        }
        let detail_top = style_top + 34.0;
        if let Some(details) = &self.details {
            if self.details_tab == ElementDetailsTab::Styles
                || self.details_tab == ElementDetailsTab::Computed
            {
                let html_line = details
                    .outer_html
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .take(120)
                    .collect::<String>();
                toolbar::draw_text(
                    frame,
                    mono_font,
                    device(TREE_SIZE),
                    device(styles_pane.left() + 10.0),
                    device(detail_top + 10.0),
                    device(styles_pane.right() - 10.0),
                    palette.text_muted,
                    &html_line,
                );
                let list_top = Self::styles_list_top(styles_pane);
                let page = self.styles_page_rows();
                for (index, property) in details
                    .computed_styles
                    .iter()
                    .skip(self.styles_offset)
                    .take(page)
                    .enumerate()
                {
                    let y = list_top + index as f32 * STYLE_ROW;
                    let name = format!("{}:", property.name);
                    let pen = toolbar::draw_text(
                        frame,
                        mono_font,
                        device(TREE_SIZE),
                        device(styles_pane.left() + 10.0),
                        device(y + 13.0),
                        device(styles_pane.right() - 10.0),
                        toolbar::rgba(210, 70, 60, 255),
                        &name,
                    );
                    toolbar::draw_text(
                        frame,
                        mono_font,
                        device(TREE_SIZE),
                        pen + device(4.0),
                        device(y + 13.0),
                        device(styles_pane.right() - 10.0),
                        palette.text,
                        &property.value,
                    );
                }
                let styles_max = self.styles_max_offset();
                if styles_max > 0 && page > 0 {
                    let track_height = (styles_pane.bottom() - TREE_PAD - list_top).max(0.0);
                    let total = details.computed_styles.len() as f32;
                    let thumb_height = (track_height * page as f32 / total).max(18.0);
                    let progress = self.styles_offset as f32 / styles_max as f32;
                    if let Some(path) = toolbar::rounded_rect(
                        styles_pane.right() - 8.0,
                        list_top + (track_height - thumb_height).max(0.0) * progress,
                        4.0,
                        thumb_height.min(track_height),
                        2.0,
                    ) {
                        toolbar::fill(frame, &path, colors.scrollbar, transform);
                    }
                }
            }
        } else {
            toolbar::draw_text(
                frame,
                ui_font,
                device(12.0),
                device(styles_pane.left() + 10.0),
                device(detail_top + 15.0),
                device(styles_pane.right() - 10.0),
                palette.text_muted,
                "Select an element to view its styles",
            );
        }

        toolbar::draw_text(
            frame,
            ui_font,
            device(13.0),
            device(layout_pane.left() + 12.0),
            device(layout_pane.top() + 21.0),
            device(layout_pane.right() - 10.0),
            palette.text,
            "Layout",
        );
        let model_top = layout_pane.top() + SUBHEADER + 24.0 - self.layout_offset as f32 * 17.0;
        if let Some(mut layer) = Pixmap::new(frame.width(), frame.height()) {
            self.draw_box_model(
                &mut layer,
                s,
                layout_pane,
                model_top,
                &palette,
                &colors,
                transform,
                mono_font,
            );
            if let (Some(mut mask), Some(body)) = (
                Mask::new(frame.width(), frame.height()),
                Rect::from_xywh(
                    layout_pane.left() * s,
                    (layout_pane.top() + SUBHEADER) * s,
                    layout_pane.width() * s,
                    (layout_pane.height() - SUBHEADER).max(0.0) * s,
                ),
            ) {
                mask.fill_path(
                    &PathBuilder::from_rect(body),
                    FillRule::Winding,
                    false,
                    Transform::identity(),
                );
                frame.draw_pixmap(
                    0,
                    0,
                    layer.as_ref(),
                    &PixmapPaint::default(),
                    Transform::identity(),
                    Some(&mask),
                );
            }
        }
        let layout_max = self.layout_max_offset();
        if layout_max > 0 {
            let track_top = layout_pane.top() + SUBHEADER + 4.0;
            let track_height = (layout_pane.bottom() - track_top - 4.0).max(0.0);
            let thumb_height =
                (track_height * (layout_max as f32 + 1.0) / (layout_max as f32 + 2.0)).max(18.0);
            let progress = self.layout_offset as f32 / layout_max as f32;
            if let Some(path) = toolbar::rounded_rect(
                layout_pane.right() - 8.0,
                track_top + (track_height - thumb_height).max(0.0) * progress,
                4.0,
                thumb_height.min(track_height),
                2.0,
            ) {
                toolbar::fill(frame, &path, colors.scrollbar, transform);
            }
        }
    }

    // The box-model renderer needs its pane, palette, transform and font.
    #[allow(clippy::too_many_arguments)]
    fn draw_box_model(
        &self,
        frame: &mut Pixmap,
        s: f32,
        pane: Rect,
        top: f32,
        palette: &toolbar::Palette,
        colors: &Colors,
        transform: Transform,
        font: &FontVec,
    ) {
        let device = |value: f32| value * s;
        let pane_width = pane.width().max(1.0);
        let available_height = (pane.bottom() - top).max(1.0);
        if pane_width < 64.0 || available_height < 64.0 {
            if pane_width >= 20.0
                && let Some(rect) =
                    Rect::from_xywh(pane.left(), top, pane_width, available_height.min(24.0))
            {
                toolbar::draw_text(
                    frame,
                    font,
                    device(9.0),
                    device(rect.left() + 2.0),
                    device(rect.top() + 12.0),
                    device(rect.right().max(rect.left() + 1.0) - 2.0),
                    palette.text_muted,
                    "Pane too small",
                );
            }
            return;
        }
        let width = (pane_width - 46.0).clamp(96.0, 270.0).min(pane_width);
        let height = (available_height * 0.72)
            .clamp(140.0, 220.0)
            .min((available_height - 20.0).max(80.0));
        let left = pane.left() + (pane.width() - width) / 2.0;
        let Some(margin) = Rect::from_xywh(left, top, width, height) else {
            return;
        };
        let border_inset_x = ((width - 1.0) / 4.0).clamp(1.0, 22.0);
        let border_inset_y = ((height - 1.0) / 4.0).clamp(1.0, 24.0);
        let border_width = (width - 2.0 * border_inset_x).max(1.0);
        let border_height = (height - 2.0 * border_inset_y).max(1.0);
        let Some(border) = Rect::from_xywh(
            left + border_inset_x,
            top + border_inset_y,
            border_width,
            border_height,
        ) else {
            return;
        };
        let padding_inset_x = ((border.width() - 1.0) / 4.0).clamp(1.0, 20.0);
        let padding_inset_y = ((border.height() - 1.0) / 4.0).clamp(1.0, 20.0);
        let Some(padding) = Rect::from_xywh(
            border.left() + padding_inset_x,
            border.top() + padding_inset_y,
            (border.width() - 2.0 * padding_inset_x).max(1.0),
            (border.height() - 2.0 * padding_inset_y).max(1.0),
        ) else {
            return;
        };
        let content_width = (padding.width() * 0.36).max(1.0).min(padding.width());
        let content_height = (padding.height() * 0.42).max(1.0).min(padding.height());
        let Some(content) = Rect::from_xywh(
            padding.left() + (padding.width() - content_width) / 2.0,
            padding.top() + (padding.height() - content_height) / 2.0,
            content_width,
            content_height,
        ) else {
            return;
        };
        toolbar::fill(
            frame,
            &PathBuilder::from_rect(margin),
            toolbar::rgba(249, 204, 164, 255),
            transform,
        );
        toolbar::stroke(
            frame,
            &PathBuilder::from_rect(margin),
            colors.punctuation,
            1.0,
            transform,
        );
        toolbar::fill(
            frame,
            &PathBuilder::from_rect(border),
            toolbar::rgba(255, 226, 171, 255),
            transform,
        );
        toolbar::stroke(
            frame,
            &PathBuilder::from_rect(border),
            colors.punctuation,
            1.0,
            transform,
        );
        toolbar::fill(
            frame,
            &PathBuilder::from_rect(padding),
            toolbar::rgba(196, 205, 143, 255),
            transform,
        );
        toolbar::stroke(
            frame,
            &PathBuilder::from_rect(padding),
            colors.punctuation,
            1.0,
            transform,
        );
        toolbar::fill(
            frame,
            &PathBuilder::from_rect(content),
            toolbar::rgba(151, 187, 197, 255),
            transform,
        );
        toolbar::stroke(
            frame,
            &PathBuilder::from_rect(content),
            colors.punctuation,
            1.0,
            transform,
        );
        for (label, rect) in [("margin", margin), ("border", border), ("padding", padding)] {
            if rect.width() >= 52.0 && rect.height() >= 24.0 {
                toolbar::draw_text(
                    frame,
                    font,
                    device(10.5),
                    device(rect.left() + 7.0),
                    device(rect.top() + 15.0),
                    device(rect.right() - 4.0),
                    palette.text,
                    label,
                );
            }
        }
        if content.width() >= 30.0 && content.height() >= 14.0 {
            toolbar::draw_text(
                frame,
                font,
                device(12.0),
                device(content.left() + 3.0),
                device(content.top() + content.height() / 2.0 + 4.0),
                device(content.right() - 3.0),
                palette.text,
                &self.layout_info.as_ref().map_or_else(
                    || "— × —".to_owned(),
                    |info| {
                        let content_size = info.content_size();
                        format!("{} × {}", content_size[0].round(), content_size[1].round())
                    },
                ),
            );
        }
        let info = self.layout_info.as_ref();
        let edge_value = |edges: Option<[f32; 4]>, index: usize| {
            edges.map_or_else(
                || "—".to_owned(),
                |values| values[index].round().to_string(),
            )
        };
        let mut draw_edge_values = |rect: Rect, edges: Option<[f32; 4]>| {
            if rect.width() < 32.0 || rect.height() < 24.0 {
                return;
            }
            let labels = [
                (
                    edge_value(edges, 0),
                    rect.left() + rect.width() / 2.0 - 8.0,
                    rect.top() + 15.0,
                ),
                (
                    edge_value(edges, 3),
                    rect.left() + 4.0,
                    rect.top() + rect.height() / 2.0 + 4.0,
                ),
                (
                    edge_value(edges, 1),
                    rect.right() - 20.0,
                    rect.top() + rect.height() / 2.0 + 4.0,
                ),
                (
                    edge_value(edges, 2),
                    rect.left() + rect.width() / 2.0 - 8.0,
                    rect.bottom() - 5.0,
                ),
            ];
            for (label, x, y) in labels {
                toolbar::draw_text(
                    frame,
                    font,
                    device(10.0),
                    device(x),
                    device(y),
                    device((x + 18.0).min(rect.right() - 2.0)),
                    palette.text_muted,
                    &label,
                );
            }
        };
        draw_edge_values(margin, info.map(|info| info.margins));
        draw_edge_values(border, info.map(|info| info.borders));
        draw_edge_values(padding, info.map(|info| info.paddings));

        let edge_summary = |edges: Option<[f32; 4]>| {
            edges.map_or_else(
                || "unavailable".to_owned(),
                |values| {
                    format!(
                        "{} / {} / {} / {}",
                        values[0].round(),
                        values[1].round(),
                        values[2].round(),
                        values[3].round()
                    )
                },
            )
        };
        let body_top = pane.top() + SUBHEADER + 4.0;
        let body_bottom = pane.bottom() - 4.0;
        let table_top = margin.bottom() + 28.0;
        let table_drawn = pane.width() >= 180.0;
        if table_drawn {
            let label_width = 52.0;
            let table_left = pane.left() + 10.0;
            let values_left = table_left + label_width;
            let column_width = ((pane.right() - 10.0 - values_left) / 4.0).max(1.0);
            let mut draw_cell = |text: &str, left: f32, width: f32, y: f32, color: Color| {
                let size = 9.5;
                let text_width = toolbar::text_advance(font, size, text);
                let x = left + (width - text_width).max(0.0) / 2.0;
                toolbar::draw_text(
                    frame,
                    font,
                    device(size),
                    device(x),
                    device(y),
                    device((left + width - 2.0).min(pane.right() - 4.0)),
                    color,
                    text,
                );
            };
            for (index, label) in ["T", "R", "B", "L"].into_iter().enumerate() {
                let x = values_left + index as f32 * column_width;
                if table_top >= body_top && table_top <= body_bottom {
                    draw_cell(label, x, column_width, table_top, palette.text_muted);
                }
            }
            let mut draw_row = |label: &str, edges: Option<[f32; 4]>, row: usize| {
                let y = table_top + 17.0 + row as f32 * 17.0;
                if y < body_top || y > body_bottom {
                    return;
                }
                draw_cell(label, table_left, label_width, y, palette.text);
                for index in 0..4 {
                    let x = values_left + index as f32 * column_width;
                    let value = edge_value(edges, index);
                    draw_cell(&value, x, column_width, y, palette.text_muted);
                }
            };
            draw_row("margin", info.map(|info| info.margins), 0);
            draw_row("border", info.map(|info| info.borders), 1);
            draw_row("padding", info.map(|info| info.paddings), 2);
            let grid_top = (table_top - 7.0).max(body_top);
            let grid_bottom = (table_top + 51.0).min(body_bottom);
            if grid_bottom > grid_top {
                for x in [
                    table_left,
                    values_left,
                    values_left + column_width,
                    values_left + 2.0 * column_width,
                    values_left + 3.0 * column_width,
                    pane.right() - 10.0,
                ] {
                    hairline_vertical(frame, x, grid_top, grid_bottom, colors.separator, transform);
                }
                for y in [
                    table_top - 7.0,
                    table_top + 10.0,
                    table_top + 27.0,
                    table_top + 44.0,
                    table_top + 61.0,
                ] {
                    if y >= body_top && y <= body_bottom {
                        hairline(
                            frame,
                            table_left,
                            pane.right() - 10.0,
                            y,
                            colors.separator,
                            transform,
                        );
                    }
                }
            }
        }

        let mut lines = Vec::new();
        if let Some(info) = info {
            let content_size = info.content_size();
            lines.push(format!(
                "Size: {} × {} | Content: {} × {}",
                info.size[0].round(),
                info.size[1].round(),
                content_size[0].round(),
                content_size[1].round()
            ));
            if !table_drawn {
                lines.push(format!("Margin: {}", edge_summary(Some(info.margins))));
                lines.push(format!("Border: {}", edge_summary(Some(info.borders))));
                lines.push(format!("Padding: {}", edge_summary(Some(info.paddings))));
            }
            lines.push(format!(
                "Position (x, y): {}",
                info.position.map_or_else(
                    || "unavailable".to_owned(),
                    |position| format!("{}, {}", position[0].round(), position[1].round()),
                )
            ));
            if info.layout_properties.is_empty() {
                lines.push("Flex/Grid: unavailable".to_owned());
            } else {
                lines.extend(
                    info.layout_properties
                        .iter()
                        .map(|(name, value)| format!("{name}: {value}")),
                );
            }
        } else {
            lines.extend([
                "Size: unavailable | Content: unavailable".to_owned(),
                "Margin: unavailable".to_owned(),
                "Border: unavailable".to_owned(),
                "Padding: unavailable".to_owned(),
                "Position (x, y): unavailable".to_owned(),
                "Flex/Grid: unavailable".to_owned(),
            ]);
        }
        let properties_top = if table_drawn {
            table_top + 82.0
        } else {
            table_top + 4.0
        };
        let max_lines = ((pane.bottom() - properties_top - 6.0) / 17.0)
            .floor()
            .max(0.0) as usize;
        for (index, line) in lines.into_iter().take(max_lines).enumerate() {
            let y = properties_top + index as f32 * 17.0;
            if y < body_top || y > body_bottom {
                continue;
            }
            toolbar::draw_text(
                frame,
                font,
                device(10.5),
                device(pane.left() + 10.0),
                device(y),
                device(pane.right() - 10.0),
                palette.text_muted,
                &line,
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
        toolbar::draw_text(
            frame,
            font,
            device(TREE_SIZE),
            device(bounds.left() + 14.0),
            device((bottom - 10.0).max(top + 14.0)),
            clip,
            palette.text,
            &format!("> {}", self.console_prompt),
        );
        if self.console.entries().len() > self.visible && self.visible > 0 {
            let track_height = (bottom - TREE_PAD - top).max(0.0);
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
            DockTab::Storage => "Live page storage · Delete removes".to_owned(),
            DockTab::Console => "JavaScript messages · session log".to_owned(),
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
/// Height of one CSS property row in the Styles pane, in logical pixels.
const STYLE_ROW: f32 = 22.0;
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

fn hairline_vertical(
    frame: &mut Pixmap,
    x: f32,
    top: f32,
    bottom: f32,
    color: Color,
    transform: Transform,
) {
    if let Some(rect) = Rect::from_xywh(x, top, 1.0, bottom - top) {
        toolbar::fill(frame, &PathBuilder::from_rect(rect), color, transform);
    }
}

fn draw_disclosure(
    frame: &mut Pixmap,
    x: f32,
    center_y: f32,
    collapsed: bool,
    color: Color,
    transform: Transform,
) {
    let mut triangle = PathBuilder::new();
    if collapsed {
        triangle.move_to(x + 2.0, center_y - 4.0);
        triangle.line_to(x + 2.0, center_y + 4.0);
        triangle.line_to(x + 7.0, center_y);
    } else {
        triangle.move_to(x, center_y - 2.0);
        triangle.line_to(x + 8.0, center_y - 2.0);
        triangle.line_to(x + 4.0, center_y + 3.0);
    }
    triangle.close();
    if let Some(path) = triangle.finish() {
        toolbar::fill(frame, &path, color, transform);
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
        assert_eq!(panel.tab_choices().len(), DockTab::ALL.len());
        assert!(panel.dismiss_menu());
        panel.dock_mouse(center, true);
        assert!(panel.dock_mouse(Some((0.0, 0.0)), true));
        assert!(!panel.tab_menu_open);
        assert_eq!(panel.tab(), DockTab::Elements);
        panel.resize(1000.0, 600.0);
        assert!(!panel.compact_tabs());
        assert_eq!(panel.tab_rects().count(), DockTab::ALL.len());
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
            panel.rows,
            [
                (0, "<html>"),
                (1, "<head>"),
                (2, "<title>"),
                (1, "<body>"),
                (2, "<main>"),
                (3, "<p>")
            ]
            .map(|(d, s)| (d, s.to_owned()))
        );
        let fragment = ElementsPanel::new(Some("<p>Only this element</p>"));
        assert_eq!(fragment.rows, [(0, "<p>".to_owned())]);
        assert!(ElementsPanel::new(None).message.is_some());
        assert!(ElementsPanel::new(Some("")).rows.is_empty());
    }

    #[test]
    fn element_tree_hover_is_identified_and_clipped_to_the_tree_pane() {
        let mut panel = ElementsPanel::new(Some("<div><p>one</p><span>two</span></div>"));
        panel.resize(1000.0, 600.0);
        let bounds = panel.bounds.unwrap();
        let (tree_pane, styles_pane, _) = ElementsPanel::element_panes(bounds);
        let first = ElementsPanel::element_row_rect(tree_pane, 0).unwrap();
        let second = ElementsPanel::element_row_rect(tree_pane, 1).unwrap();
        let center_y = |rect: Rect| f64::from((rect.top() + rect.bottom()) / 2.0);

        assert_eq!(first.left(), tree_pane.left());
        assert_eq!(first.right(), tree_pane.right());
        assert!(first.right() < bounds.right());
        assert_eq!(
            panel.hover_tree_at(Some((f64::from(first.left() + 24.0), center_y(first)))),
            panel.row_nodes.first().copied()
        );
        assert_eq!(
            panel.hover_tree_at(Some((f64::from(second.left() + 24.0), center_y(second)))),
            panel.row_nodes.get(1).copied()
        );
        assert_eq!(
            panel.hover_tree_at(Some((f64::from(styles_pane.left() + 8.0), center_y(first)))),
            None
        );
    }

    #[test]
    fn hover_inspect_button_uses_a_wide_click_target() {
        let mut panel = ElementsPanel::new(Some("<p>row</p>"));
        panel.resize(1000.0, 600.0);
        let bounds = panel.bounds.unwrap();
        let (tree_pane, _, _) = ElementsPanel::element_panes(bounds);

        assert!(panel.click(Some((
            f64::from(tree_pane.left() + 120.0),
            f64::from(tree_pane.top() + 15.0),
        ))));
        assert!(panel.inspect_enabled());
    }

    #[test]
    fn inspected_page_element_is_revealed_and_marked_distinctly() {
        let mut panel = ElementsPanel::new(Some(&"<p>row</p>".repeat(100)));
        panel.resize(1000.0, 300.0);
        let target = *panel.row_nodes.last().unwrap();

        panel.select_inspected_element(Some(target));

        let index = panel
            .row_nodes
            .iter()
            .position(|node| *node == target)
            .unwrap();
        assert!(index >= panel.offset);
        assert!(index < panel.offset + panel.page_rows());
        assert_eq!(panel.inspected_node, Some(target));
        assert_eq!(panel.selected_element(), Some(target));
    }

    #[test]
    fn clicking_anywhere_on_a_collapsible_row_toggles_it() {
        let mut panel = ElementsPanel::new(Some("<div><p>child</p></div>"));
        panel.resize(1000.0, 600.0);
        let bounds = panel.bounds.unwrap();
        let (tree_pane, _, _) = ElementsPanel::element_panes(bounds);
        let row = ElementsPanel::element_row_rect(tree_pane, 0).unwrap();
        let node = panel.row_nodes[0];
        assert!(
            !panel
                .element_tree
                .as_ref()
                .unwrap()
                .row(node)
                .unwrap()
                .collapsed
        );

        let click = Some((
            f64::from(tree_pane.right() - SCROLLBAR_GUTTER - 6.0),
            f64::from((row.top() + row.bottom()) / 2.0),
        ));
        assert!(panel.click(click));
        assert_eq!(panel.inspected_node, Some(node));
        assert!(
            panel
                .element_tree
                .as_ref()
                .unwrap()
                .row(node)
                .unwrap()
                .collapsed
        );
        assert_eq!(panel.rows.len(), 1);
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
        assert!(panel.click(first_row), "clicking a request selects it");
        assert_eq!(panel.network_view.selected(), Some(1));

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

    #[test]
    fn layout_is_owned_by_the_right_pane_and_tracks_geometry() {
        let mut panel = ElementsPanel::new(Some("<div></div>"));
        panel.resize(900.0, 600.0);
        let bounds = panel.bounds.unwrap();
        let (_, styles, layout) = ElementsPanel::element_panes(bounds);

        panel.set_layout_info(
            Some((
                [120.0, 48.0],
                [1.0, 2.0, 3.0, 4.0],
                [5.0, 6.0, 7.0, 8.0],
                [9.0, 10.0, 11.0, 12.0],
            )),
            Some([32.0, 64.0]),
        );
        assert_eq!(
            panel.layout_info,
            Some(LayoutInfo {
                size: [120.0, 48.0],
                margins: [1.0, 2.0, 3.0, 4.0],
                paddings: [5.0, 6.0, 7.0, 8.0],
                borders: [9.0, 10.0, 11.0, 12.0],
                position: Some([32.0, 64.0]),
                layout_properties: Vec::new(),
            })
        );
        assert_eq!(
            panel.layout_info.as_ref().unwrap().content_size(),
            [84.0, 16.0]
        );

        let styles_tab = (
            f64::from(styles.left() + 30.0),
            f64::from(styles.top() + 10.0),
        );
        assert!(panel.click(Some(styles_tab)));
        assert_eq!(panel.details_tab, ElementDetailsTab::Styles);
        assert!(panel.click(Some((
            f64::from(layout.left() + 20.0),
            f64::from(layout.top() + 10.0),
        ))));
        assert_eq!(panel.details_tab, ElementDetailsTab::Styles);
        panel.scroll_at(
            100.0,
            Some((
                f64::from(layout.left() + 20.0),
                f64::from(layout.top() + SUBHEADER + 40.0),
            )),
        );
        assert!(panel.layout_offset > 0);
    }

    #[test]
    fn styles_pane_scrolls_its_css_properties_and_resets_for_a_new_element() {
        use devtools::elements::details::StyleProperty;
        let mut panel = ElementsPanel::new(Some("<body><div></div><p></p></body>"));
        panel.resize(900.0, 600.0);
        let (_, styles, layout) = ElementsPanel::element_panes(panel.bounds.unwrap());
        let nodes = panel.row_nodes.clone();
        let details = |node| ElementDetails {
            node,
            tag_name: "div".to_owned(),
            attributes: Vec::new(),
            outer_html: "<div></div>".to_owned(),
            computed_styles: (0..80)
                .map(|index| StyleProperty {
                    name: format!("prop-{index}"),
                    value: "1px".to_owned(),
                })
                .collect(),
        };
        panel.set_element_details(Some(details(nodes[0])));
        let page = panel.styles_page_rows();
        assert!(page > 0 && page < 80);
        let over_styles = Some((
            f64::from(styles.left() + 20.0),
            f64::from(ElementsPanel::styles_list_top(styles) + 30.0),
        ));

        panel.scroll_at(3.0, over_styles);
        assert_eq!(panel.styles_offset, 3);
        assert_eq!(panel.offset, 0, "the element tree does not scroll");
        assert_eq!(panel.layout_offset, 0, "the Layout pane does not scroll");

        // Scrolling stops once the last property is in view.
        panel.scroll_at(1000.0, over_styles);
        assert_eq!(panel.styles_offset, 80 - page);
        panel.scroll_at(-1000.0, over_styles);
        assert_eq!(panel.styles_offset, 0);

        // Scrolling the Layout pane leaves the properties where they are.
        panel.scroll_at(2.0, over_styles);
        panel.scroll_at(
            100.0,
            Some((
                f64::from(layout.left() + 20.0),
                f64::from(layout.top() + SUBHEADER + 40.0),
            )),
        );
        assert_eq!(panel.styles_offset, 2);

        // Refreshing the same element keeps the position; a new one resets.
        panel.set_element_details(Some(details(nodes[0])));
        assert_eq!(panel.styles_offset, 2);
        panel.set_element_details(Some(details(nodes[1])));
        assert_eq!(panel.styles_offset, 0);
    }

    #[test]
    fn drawing_a_short_or_narrow_layout_pane_does_not_panic() {
        let Some(font) = crate::page_source::load_font() else {
            eprintln!("skipping: system font unavailable");
            return;
        };
        let mut panel = ElementsPanel::new(Some("<div></div>"));
        panel.set_layout_info(
            Some((
                [120.0, 48.0],
                [1.0, 2.0, 3.0, 4.0],
                [5.0, 6.0, 7.0, 8.0],
                [9.0, 10.0, 11.0, 12.0],
            )),
            Some([32.0, 64.0]),
        );
        let palette = toolbar::palette(false);
        let colors = Colors::new(false);
        let mut frame = Pixmap::new(160, 120).unwrap();

        panel.draw_box_model(
            &mut frame,
            1.0,
            Rect::from_xywh(0.0, 0.0, 100.0, 70.0).unwrap(),
            30.0,
            &palette,
            &colors,
            Transform::identity(),
            &font,
        );
        panel.draw_box_model(
            &mut frame,
            1.0,
            Rect::from_xywh(0.0, 0.0, 40.0, 120.0).unwrap(),
            10.0,
            &palette,
            &Colors::new(false),
            Transform::identity(),
            &font,
        );
    }
}
