//! DOM-backed state for the Elements panel's collapsible HTML tree.

use std::collections::HashSet;

use html::{HTMLDocument, NodeID, NodeKind};

/// Maximum number of visible element rows built for one document.
pub const MAX_TREE_ROWS: usize = 20_000;

/// One visible element row in document order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ElementTreeRow {
    /// Stable identifier of the corresponding element in the source document.
    pub node: NodeID,
    /// Number of element ancestors displayed above this row.
    pub depth: usize,
    /// Lowercase element name, such as `"div"` or `"main"`.
    pub tag_name: String,
    /// Element attributes in source-document order.
    pub attributes: Vec<(String, String)>,
    /// Whether this element has at least one element child.
    pub has_children: bool,
    /// Whether this row's children are currently hidden.
    pub collapsed: bool,
}

impl ElementTreeRow {
    /// Formats the opening tag and its attributes for display in an HTML tree.
    pub fn label(&self) -> String {
        let attributes = self
            .attributes
            .iter()
            .map(|(name, value)| format!(" {name}=\"{value}\""))
            .collect::<String>();
        format!("<{}{attributes}>", self.tag_name)
    }
}

/// A flattened, collapsible view of an [`HTMLDocument`]'s element hierarchy.
///
/// The tree owns a document snapshot. Call [`Self::replace_document`] when a
/// newer live DOM snapshot is available; IDs that remain valid keep their
/// collapsed and selected state.
#[derive(Clone, Debug)]
pub struct ElementTree {
    document: HTMLDocument,
    rows: Vec<ElementTreeRow>,
    collapsed: HashSet<NodeID>,
    selected: Option<NodeID>,
}

impl ElementTree {
    /// Builds a tree from an HTML document snapshot.
    pub fn new(document: HTMLDocument) -> Self {
        let mut tree = Self {
            document,
            rows: Vec::new(),
            collapsed: HashSet::new(),
            selected: None,
        };
        tree.rebuild();
        tree
    }

    /// Parses and builds a tree from an HTML source string.
    pub fn from_html(source: impl Into<String>) -> Self {
        let source = source.into();
        Self::new(html::parse_raw_html(source))
    }

    /// Replaces the document snapshot and rebuilds visible rows.
    ///
    /// Collapsed branches and selection are retained only for element IDs
    /// that still exist in the new document.
    pub fn replace_document(&mut self, document: HTMLDocument) {
        self.document = document;
        let valid_elements = self
            .document
            .get_nodes()
            .iter()
            .enumerate()
            .filter(|(_, node)| matches!(node.get_kind(), NodeKind::Element(_)))
            .map(|(index, _)| NodeID::new(index))
            .collect::<HashSet<_>>();
        self.collapsed.retain(|node| valid_elements.contains(node));
        if self.selected.is_some_and(|node| !self.is_element(node)) {
            self.selected = None;
        }
        self.rebuild();
    }

    /// Returns visible element rows in document order.
    pub fn rows(&self) -> &[ElementTreeRow] {
        &self.rows
    }

    /// Returns the current selection, if any.
    pub fn selected_node(&self) -> Option<NodeID> {
        self.selected
    }

    /// Returns the row for a currently visible node.
    pub fn row(&self, node: NodeID) -> Option<&ElementTreeRow> {
        self.rows.iter().find(|row| row.node == node)
    }

    /// Returns whether `node` identifies an element in the current snapshot.
    pub fn contains_element(&self, node: NodeID) -> bool {
        self.is_element(node)
    }

    /// Selects an element and expands its ancestors so its row is visible.
    ///
    /// Returns `false` if `node` is not an element in this document.
    pub fn select(&mut self, node: NodeID) -> bool {
        if !self.is_element(node) {
            return false;
        }
        self.selected = Some(node);
        let mut ancestor = self
            .document
            .get_node(node)
            .and_then(|node| node.get_parent());
        while let Some(id) = ancestor {
            self.collapsed.remove(&id);
            ancestor = self
                .document
                .get_node(id)
                .and_then(|node| node.get_parent());
        }
        self.rebuild();
        true
    }

    /// Clears the current element selection.
    pub fn clear_selection(&mut self) {
        self.selected = None;
    }

    /// Toggles an element's children between expanded and collapsed.
    ///
    /// Returns `false` when the element is missing or has no element children.
    pub fn toggle_collapsed(&mut self, node: NodeID) -> bool {
        if !self.has_element_children(node) {
            return false;
        }
        if !self.collapsed.insert(node) {
            self.collapsed.remove(&node);
        }
        self.rebuild();
        true
    }

    /// Returns a reference to the document snapshot used by this tree.
    pub fn document(&self) -> &HTMLDocument {
        &self.document
    }

    fn is_element(&self, node: NodeID) -> bool {
        matches!(
            self.document.get_node(node).map(|node| node.get_kind()),
            Some(NodeKind::Element(_))
        )
    }

    fn has_element_children(&self, node: NodeID) -> bool {
        self.document.get_node(node).is_some_and(|node| {
            node.get_children().iter().any(|child| {
                matches!(
                    self.document.get_node(*child).map(|node| node.get_kind()),
                    Some(NodeKind::Element(_))
                )
            })
        })
    }

    fn rebuild(&mut self) {
        fn visit(
            document: &HTMLDocument,
            id: NodeID,
            depth: usize,
            collapsed: &HashSet<NodeID>,
            rows: &mut Vec<ElementTreeRow>,
        ) {
            if rows.len() >= MAX_TREE_ROWS {
                return;
            }
            let Some(node) = document.get_node(id) else {
                return;
            };
            let child_depth = if let NodeKind::Element(element) = node.get_kind() {
                let attributes = element
                    .get_attributes()
                    .iter()
                    .map(|attribute| (attribute.get_name().clone(), attribute.get_value().clone()))
                    .collect();
                let has_children = node.get_children().iter().any(|child| {
                    matches!(
                        document.get_node(*child).map(|node| node.get_kind()),
                        Some(NodeKind::Element(_))
                    )
                });
                rows.push(ElementTreeRow {
                    node: id,
                    depth,
                    tag_name: element.get_name().clone(),
                    attributes,
                    has_children,
                    collapsed: collapsed.contains(&id),
                });
                if collapsed.contains(&id) {
                    return;
                }
                depth + 1
            } else {
                depth
            };
            for child in node.get_children() {
                visit(document, *child, child_depth, collapsed, rows);
                if rows.len() >= MAX_TREE_ROWS {
                    break;
                }
            }
        }

        self.rows.clear();
        let root = *self.document.get_root();
        if let Some(node) = self.document.get_node(root) {
            for child in node.get_children() {
                visit(&self.document, *child, 0, &self.collapsed, &mut self.rows);
                if self.rows.len() >= MAX_TREE_ROWS {
                    break;
                }
            }
        }
    }
}
