//! State for inspecting and highlighting elements in the Elements panel.

use html::NodeID;

/// Tracks inspect mode, hover targets, and the selected element.
///
/// The application shell supplies page-pointer and tree-hover events, then
/// reads [`Self::highlighted_node`] to decide which page element to outline.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct InspectController {
    inspect_enabled: bool,
    page_hovered: Option<NodeID>,
    tree_hovered: Option<NodeID>,
    selected: Option<NodeID>,
}

impl InspectController {
    /// Creates an inspector with inspect mode off and no active element.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns whether page-pointer inspection is active.
    pub fn is_inspect_enabled(&self) -> bool {
        self.inspect_enabled
    }

    /// Enables or disables page-pointer inspection.
    ///
    /// Disabling inspection clears the last page-hover target. Tree hover and
    /// selection remain available, so the Elements tree can still highlight
    /// and retain its selected element.
    ///
    /// Returns `true` if the controller state changed.
    pub fn set_inspect_enabled(&mut self, enabled: bool) -> bool {
        if self.inspect_enabled == enabled {
            return false;
        }
        self.inspect_enabled = enabled;
        if !enabled {
            self.page_hovered = None;
        }
        true
    }

    /// Toggles page-pointer inspection and returns the new enabled state.
    pub fn toggle_inspect(&mut self) -> bool {
        let enabled = !self.inspect_enabled;
        self.set_inspect_enabled(enabled);
        enabled
    }

    /// Records the page element currently under the pointer.
    ///
    /// The event is ignored when inspect mode is off. Returns `true` when the
    /// accepted target differs from the previous target.
    pub fn set_page_hovered(&mut self, node: Option<NodeID>) -> bool {
        if !self.inspect_enabled || self.page_hovered == node {
            return false;
        }
        self.page_hovered = node;
        true
    }

    /// Records the HTML-tree row currently under the pointer.
    ///
    /// Tree hovering highlights the corresponding page element whether or
    /// not page-pointer inspection is active. Returns `true` when the target
    /// changes.
    pub fn set_tree_hovered(&mut self, node: Option<NodeID>) -> bool {
        if self.tree_hovered == node {
            return false;
        }
        self.tree_hovered = node;
        true
    }

    /// Selects an element in the HTML tree, or clears the selection.
    ///
    /// Selection remains the highlight target when neither the page pointer
    /// nor the HTML tree is hovering an element. Returns `true` when the
    /// selected node changes.
    pub fn set_selected(&mut self, node: Option<NodeID>) -> bool {
        if self.selected == node {
            return false;
        }
        self.selected = node;
        true
    }

    /// Returns the active highlight target.
    ///
    /// HTML-tree hover takes priority, followed by page-pointer hover while
    /// inspect mode is enabled, then the selected element.
    pub fn highlighted_node(&self) -> Option<NodeID> {
        self.tree_hovered
            .or_else(|| self.inspect_enabled.then_some(self.page_hovered).flatten())
            .or(self.selected)
    }

    /// Returns the element the UI should report as current.
    ///
    /// This uses the same priority as [`Self::highlighted_node`], ensuring
    /// the current-element label and page outline refer to the same node.
    pub fn current_node(&self) -> Option<NodeID> {
        self.highlighted_node()
    }

    /// Returns the page-pointer hover target when inspection is active.
    pub fn page_hovered(&self) -> Option<NodeID> {
        self.page_hovered
    }

    /// Returns the HTML-tree row currently hovered, if any.
    pub fn tree_hovered(&self) -> Option<NodeID> {
        self.tree_hovered
    }

    /// Returns the selected element, if any.
    pub fn selected(&self) -> Option<NodeID> {
        self.selected
    }
}
