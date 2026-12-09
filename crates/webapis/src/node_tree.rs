//! Element-scoped tree queries and mutations backing the `Element` bindings.
//!
//! These [`Document`] methods implement the tree algorithms behind
//! `Element.querySelectorAll()`, `removeChild()`, `replaceChild()`,
//! `replaceChildren()`, `before()`, `outerHTML`, and the
//! `clientWidth`/`clientHeight`/`offsetHeight` getters. They operate on the
//! document's HTML arena by [`NodeID`], so nodes keep their stable IDs when
//! they move.

use css::ComputedStyles;
use html::{HTMLDocument, NodeID, NodeKind};

use crate::document::{Document, collect_elements};
use crate::dom_exception::DomException;
use crate::selector::SelectorError;

/// One argument to a DOM method that accepts `(Node or DOMString)...`, such as
/// `Element.before()` and `Element.replaceChildren()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeInput {
    /// An existing node in the document's arena. Inserting it first removes
    /// it from its current parent, as the DOM does when a node moves.
    Node(NodeID),
    /// A string, which the DOM converts into a new `Text` node holding this
    /// data before inserting it.
    Text(String),
}

/// The size of an element's client area (its padding box, excluding
/// scrollbars), in CSS pixels, as reported by `Element.clientWidth` and
/// `Element.clientHeight`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ClientSize {
    /// Client width in CSS pixels, rounded to an integer as the CSSOM View
    /// getters require.
    pub width: f64,
    /// Client height in CSS pixels, rounded to an integer as the CSSOM View
    /// getters require.
    pub height: f64,
}

/// The viewport-relative border box returned by
/// `Element.getBoundingClientRect()`.
///
/// Values are CSS pixels.  The current webapis layout bridge represents
/// connected block boxes and the `left`/`top` offsets that are available from
/// their computed styles; inline fragmentation and scrolling are not modeled
/// yet, so those cases remain at the origin or report an empty rectangle.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BoundingClientRect {
    /// The x-coordinate of the left edge, relative to the viewport.
    pub x: f64,
    /// The y-coordinate of the top edge, relative to the viewport.
    pub y: f64,
    /// The border-box width in CSS pixels.
    pub width: f64,
    /// The border-box height in CSS pixels.
    pub height: f64,
}

impl BoundingClientRect {
    /// Returns the right edge of this rectangle in CSS pixels.
    pub fn right(self) -> f64 {
        self.x + self.width
    }

    /// Returns the bottom edge of this rectangle in CSS pixels.
    pub fn bottom(self) -> f64 {
        self.y + self.height
    }
}

impl Document {
    /// Implements `Element.querySelectorAll(selectors)` for the element
    /// `root`.
    ///
    /// Returns a static snapshot of the matching descendants of `root` in tree
    /// order; `root` itself is never a candidate. Supported selector syntax is
    /// the same as [`Document::query_selector_all`]. As in the DOM,
    /// combinators may match ancestors outside `root` (`div span` matches a
    /// span inside `root` when a `div` encloses `root`). An invalid or
    /// unsupported selector returns a [`SelectorError`], which bindings
    /// surface as a `SyntaxError`.
    pub fn query_selector_all_within(
        &self,
        root: NodeID,
        selector: &str,
    ) -> Result<Vec<NodeID>, SelectorError> {
        log::debug!("Element.querySelectorAll({selector:?})");
        let Some(document) = &self.source_document else {
            return Ok(Vec::new());
        };
        crate::selector::query_all(document, root, selector, self.focused_element())
    }

    /// Implements `Node.removeChild(child)`.
    ///
    /// Removes `child` from `parent` and returns it. The removed subtree stays
    /// in the arena with its node IDs, detached from the document. Returns
    /// [`DomException::NotFoundError`] when `child` is not a child of
    /// `parent`.
    pub fn remove_child(&mut self, parent: NodeID, child: NodeID) -> Result<NodeID, DomException> {
        let source = self
            .source_document
            .as_mut()
            .ok_or(DomException::NotFoundError)?;
        if source.get_node(child).and_then(|node| node.get_parent()) != Some(parent) {
            log::debug!("removeChild failed: node is not a child of this parent");
            return Err(DomException::NotFoundError);
        }
        source.remove(child);
        self.elements = collect_elements(source);
        Ok(child)
    }

    /// Implements `Node.replaceChild(node, child)`.
    ///
    /// Puts `node` where `child` is in `parent`'s children and returns
    /// `child`, which is left detached. If `node` already has a parent it is
    /// moved. Replacing a child with itself leaves the tree unchanged.
    ///
    /// Returns [`DomException::NotFoundError`] when `child` is not a child of
    /// `parent` or a node ID is unknown, and
    /// [`DomException::HierarchyRequestError`] when `node` is an inclusive
    /// ancestor of `parent` or the result would break the document's child
    /// rules (for example a second document element, or text at the document
    /// level).
    pub fn replace_child(
        &mut self,
        parent: NodeID,
        node: NodeID,
        child: NodeID,
    ) -> Result<NodeID, DomException> {
        self.ensure_pre_insert_validity(parent, &[node], false, &[child])?;
        let source = self.source_document.as_mut().unwrap();
        if source.get_node(child).and_then(|data| data.get_parent()) != Some(parent) {
            log::debug!("replaceChild failed: child is not a child of this parent");
            return Err(DomException::NotFoundError);
        }
        if node == child {
            return Ok(child);
        }
        source.remove(node);
        let mut children = source.get_node(parent).unwrap().get_children().clone();
        let Some(position) = children.iter().position(|sibling| *sibling == child) else {
            return Err(DomException::NotFoundError);
        };
        children[position] = node;
        source.get_mut_node(parent).unwrap().set_children(children);
        source.get_mut_node(node).unwrap().set_parent(Some(parent));
        source.get_mut_node(child).unwrap().set_parent(None);
        self.elements = collect_elements(source);
        Ok(child)
    }

    /// Implements `ParentNode.replaceChildren(...nodes)`.
    ///
    /// Removes every child of `parent` and then appends `nodes` in order.
    /// [`NodeInput::Text`] values become new text nodes. A node listed more
    /// than once ends up at its last position, as when the DOM gathers the
    /// arguments into a `DocumentFragment`. On error the tree is unchanged;
    /// errors are the same as for [`Document::replace_child`].
    pub fn replace_children(
        &mut self,
        parent: NodeID,
        nodes: &[NodeInput],
    ) -> Result<(), DomException> {
        let (ids, has_text) = split_inputs(nodes);
        let current_children = self
            .source_document
            .as_ref()
            .and_then(|source| source.get_node(parent))
            .map(|node| node.get_children().clone())
            .unwrap_or_default();
        self.ensure_pre_insert_validity(parent, &ids, has_text, &current_children)?;
        let new_children = self.materialize(nodes);
        let source = self.source_document.as_mut().unwrap();
        for old_child in current_children {
            source.get_mut_node(old_child).unwrap().set_parent(None);
        }
        source
            .get_mut_node(parent)
            .unwrap()
            .set_children(Vec::new());
        for node in &new_children {
            source.remove(*node);
            source.get_mut_node(*node).unwrap().set_parent(Some(parent));
        }
        source
            .get_mut_node(parent)
            .unwrap()
            .set_children(new_children);
        self.elements = collect_elements(source);
        Ok(())
    }

    /// Implements `ChildNode.before(...nodes)` for `node`.
    ///
    /// Inserts `nodes` into `node`'s parent immediately before `node`, in
    /// argument order. [`NodeInput::Text`] values become new text nodes. When
    /// `node` has no parent this is a no-op, as in the DOM. Nodes passed that
    /// are already earlier siblings of `node` are moved rather than used as
    /// the insertion point, following the DOM's "viable previous sibling"
    /// rule. Errors are the same as for [`Document::replace_child`].
    pub fn before(&mut self, node: NodeID, nodes: &[NodeInput]) -> Result<(), DomException> {
        let Some(source) = &self.source_document else {
            return Ok(());
        };
        let Some(parent) = source.get_node(node).and_then(|data| data.get_parent()) else {
            return Ok(());
        };
        let (ids, has_text) = split_inputs(nodes);
        let siblings = source.get_node(parent).unwrap().get_children().clone();
        let position = siblings
            .iter()
            .position(|sibling| *sibling == node)
            .ok_or(DomException::NotFoundError)?;
        let viable_previous = siblings[..position]
            .iter()
            .rev()
            .find(|sibling| !ids.contains(sibling))
            .copied();
        self.ensure_pre_insert_validity(parent, &ids, has_text, &[])?;
        let inserted = self.materialize(nodes);
        let source = self.source_document.as_mut().unwrap();
        for id in &inserted {
            source.remove(*id);
        }
        let mut children = source.get_node(parent).unwrap().get_children().clone();
        let index = viable_previous
            .and_then(|previous| children.iter().position(|sibling| *sibling == previous))
            .map_or(0, |index| index + 1);
        for (offset, id) in inserted.iter().enumerate() {
            children.insert(index + offset, *id);
            source.get_mut_node(*id).unwrap().set_parent(Some(parent));
        }
        source.get_mut_node(parent).unwrap().set_children(children);
        self.elements = collect_elements(source);
        Ok(())
    }

    /// Implements `ChildNode.after(...nodes)` for `node`.
    ///
    /// Inserts nodes immediately after `node` in argument order. Detached
    /// nodes are a no-op; existing nodes are moved according to the DOM's
    /// viable-next-sibling rule.
    pub fn after(&mut self, node: NodeID, nodes: &[NodeInput]) -> Result<(), DomException> {
        let Some(source) = &self.source_document else {
            return Ok(());
        };
        let Some(parent) = source.get_node(node).and_then(|data| data.get_parent()) else {
            return Ok(());
        };
        let (ids, has_text) = split_inputs(nodes);
        let siblings = source.get_node(parent).unwrap().get_children().clone();
        let position = siblings
            .iter()
            .position(|sibling| *sibling == node)
            .ok_or(DomException::NotFoundError)?;
        let viable_next = siblings[position + 1..]
            .iter()
            .find(|sibling| !ids.contains(sibling))
            .copied();
        self.ensure_pre_insert_validity(parent, &ids, has_text, &[])?;
        let inserted = self.materialize(nodes);
        let source = self.source_document.as_mut().unwrap();
        for id in &inserted {
            source.remove(*id);
        }
        let mut children = source.get_node(parent).unwrap().get_children().clone();
        let index = viable_next
            .and_then(|next| children.iter().position(|sibling| *sibling == next))
            .unwrap_or(children.len());
        for (offset, id) in inserted.iter().enumerate() {
            children.insert(index + offset, *id);
            source.get_mut_node(*id).unwrap().set_parent(Some(parent));
        }
        source.get_mut_node(parent).unwrap().set_children(children);
        self.elements = collect_elements(source);
        Ok(())
    }

    /// Implements `Element.replaceWith(...nodes)` for `node`.
    ///
    /// Node arguments are moved into the former element's position and string
    /// arguments become text nodes. Document fragments contribute their
    /// children and are emptied. A detached element is unchanged, and passing
    /// the element itself contributes no replacement node, matching the DOM
    /// `ChildNode.replaceWith()` algorithm.
    pub fn replace_with(&mut self, node: NodeID, nodes: &[NodeInput]) -> Result<(), DomException> {
        let (parent, original_children, target_position) = {
            let Some(source) = &self.source_document else {
                return Ok(());
            };
            let Some(parent) = source.get_node(node).and_then(|data| data.get_parent()) else {
                return Ok(());
            };
            let original_children = source
                .get_node(parent)
                .ok_or(DomException::NotFoundError)?
                .get_children()
                .clone();
            let target_position = original_children
                .iter()
                .position(|child| *child == node)
                .ok_or(DomException::NotFoundError)?;
            (parent, original_children, target_position)
        };

        let materialized = self.materialize(nodes);
        let source = self.source_document.as_ref().unwrap();
        let mut replacement = Vec::new();
        let mut fragments = Vec::new();
        for id in materialized {
            if id == node {
                continue;
            }
            let data = source.get_node(id).ok_or(DomException::NotFoundError)?;
            if matches!(data.get_kind(), NodeKind::DocumentFragment) {
                fragments.push(id);
                replacement.extend(data.get_children().iter().copied());
            } else {
                replacement.push(id);
            }
        }
        let has_text = replacement.iter().any(|id| {
            source
                .get_node(*id)
                .is_some_and(|data| matches!(data.get_kind(), NodeKind::Text(_)))
        });
        self.ensure_pre_insert_validity(parent, &replacement, has_text, &[node])?;

        let insertion_index = original_children[..target_position]
            .iter()
            .filter(|child| !replacement.contains(child))
            .count();
        let mut children = original_children;
        children.retain(|child| *child != node && !replacement.contains(child));
        children.splice(
            insertion_index..insertion_index,
            replacement.iter().copied(),
        );

        let source = self.source_document.as_mut().unwrap();
        for id in &replacement {
            source.remove(*id);
        }
        source.remove(node);
        source.get_mut_node(node).unwrap().set_parent(None);
        for id in &replacement {
            source.get_mut_node(*id).unwrap().set_parent(Some(parent));
        }
        source.get_mut_node(parent).unwrap().set_children(children);
        for fragment in fragments {
            source
                .get_mut_node(fragment)
                .unwrap()
                .set_children(Vec::new());
        }
        self.elements = collect_elements(source);
        Ok(())
    }

    /// Implements `ParentNode.append(...nodes)` for `parent`.
    ///
    /// Appends `nodes` after `parent`'s existing children, in argument order.
    /// [`NodeInput::Text`] values become new text nodes. A node that already
    /// has a parent is moved. A node listed more than once ends up at its last
    /// position, as when the DOM gathers the arguments into a
    /// `DocumentFragment`. An empty list changes nothing. On error the tree
    /// is unchanged; errors are the same as for [`Document::replace_child`].
    pub fn append(&mut self, parent: NodeID, nodes: &[NodeInput]) -> Result<(), DomException> {
        if nodes.is_empty() {
            return Ok(());
        }
        let (ids, has_text) = split_inputs(nodes);
        self.ensure_pre_insert_validity(parent, &ids, has_text, &[])?;
        let inserted = self.materialize(nodes);
        let source = self.source_document.as_mut().unwrap();
        for id in &inserted {
            source.remove(*id);
        }
        let mut children = source.get_node(parent).unwrap().get_children().clone();
        for id in &inserted {
            children.push(*id);
            source.get_mut_node(*id).unwrap().set_parent(Some(parent));
        }
        source.get_mut_node(parent).unwrap().set_children(children);
        self.elements = collect_elements(source);
        log::debug!("Element.append inserted {} nodes", inserted.len());
        Ok(())
    }

    /// Implements `ParentNode.prepend(...nodes)` for `parent`.
    ///
    /// Inserts `nodes` before `parent`'s existing children, in argument order.
    /// [`NodeInput::Text`] values become new text nodes. Existing nodes are
    /// moved, and repeated nodes end up at their last position, matching the
    /// DOM's conversion of the arguments into a `DocumentFragment`.
    pub fn prepend(&mut self, parent: NodeID, nodes: &[NodeInput]) -> Result<(), DomException> {
        if nodes.is_empty() {
            return Ok(());
        }
        let (ids, has_text) = split_inputs(nodes);
        self.ensure_pre_insert_validity(parent, &ids, has_text, &[])?;
        let inserted = self.materialize(nodes);
        let source = self.source_document.as_mut().unwrap();
        for id in &inserted {
            source.remove(*id);
        }
        let mut children = source.get_node(parent).unwrap().get_children().clone();
        for id in inserted.iter().rev() {
            children.insert(0, *id);
            source.get_mut_node(*id).unwrap().set_parent(Some(parent));
        }
        source.get_mut_node(parent).unwrap().set_children(children);
        self.elements = collect_elements(source);
        log::debug!("Element.prepend inserted {} nodes", inserted.len());
        Ok(())
    }

    /// Implements the `Element.outerHTML` getter.
    ///
    /// Serializes `node` and its descendants with the HTML fragment
    /// serialization rules of [`HTMLDocument::outer_html`], including its
    /// limitations. Returns `None` for an unknown node ID.
    pub fn outer_html(&self, node: NodeID) -> Option<String> {
        self.source_document.as_ref()?.outer_html(node)
    }

    /// Implements the `Element.innerHTML` getter: the children of `node`
    /// serialized as an HTML fragment, with the limitations of
    /// [`HTMLDocument::node_inner_html`]. Returns `None` for an unknown node.
    pub fn inner_html_of(&self, node: NodeID) -> Option<String> {
        self.source_document.as_ref()?.node_inner_html(node)
    }

    /// Parses `markup` as an HTML fragment into a new, detached
    /// `DocumentFragment` node of this document and returns its ID.
    ///
    /// This backs `Range.createContextualFragment()` and the
    /// `Element.innerHTML` setter.
    ///
    /// Limitations: the markup is always parsed as if inside `<body>`, not
    /// in the context element's parsing mode, so table-section, `<select>`,
    /// and foreign-content contexts may produce a different tree than a
    /// browser would. `<script>` elements created from markup never run.
    pub fn parse_fragment(&mut self, markup: &str) -> NodeID {
        let parsed = html::parse_raw_html(format!(
            "<!DOCTYPE html><html><head></head><body>{markup}</body></html>"
        ));
        let body = find_body(&parsed);
        let source = self.source_document.get_or_insert_with(HTMLDocument::new);
        let fragment = source.push_node(NodeKind::DocumentFragment);
        if let Some(body) = body {
            for child in parsed.get_node(body).unwrap().get_children() {
                import_subtree(&parsed, source, *child, fragment);
            }
        }
        fragment
    }

    /// Implements the `Element.innerHTML` setter: replaces the children of
    /// `node` with the nodes parsed from `markup` (see
    /// [`Self::parse_fragment`] for the parsing limitations).
    ///
    /// The removed children stay allocated, detached, so script wrappers
    /// that still refer to them keep working.
    pub fn set_inner_html(&mut self, node: NodeID, markup: &str) -> Result<(), DomException> {
        let fragment = self.parse_fragment(markup);
        let source = self
            .source_document
            .as_mut()
            .ok_or(DomException::NotFoundError)?;
        if source.get_node(node).is_none() {
            return Err(DomException::NotFoundError);
        }
        for child in source.get_node(node).unwrap().get_children().clone() {
            source.remove(child);
        }
        for child in source.get_node(fragment).unwrap().get_children().clone() {
            source.append_child(node, child);
        }
        self.elements = collect_elements(source);
        Ok(())
    }

    /// Implements the `Element.clientWidth` and `Element.clientHeight`
    /// getters for `node`.
    ///
    /// Limitation: script bindings have no access to layout results, so the
    /// size is derived from the cascaded `width`/`height` when they are
    /// absolute `px` lengths: the padding box is the content size plus
    /// `padding-*`, or, with `box-sizing: border-box`, the declared size minus
    /// the `border-*-width` longhands. Auto, percentage, and other unit sizes
    /// report `0`. As the CSSOM View spec requires, detached elements and
    /// elements with `display: none` or `display: inline` also report `0`.
    /// An element with no cascaded `display` value is treated as a block box.
    pub fn client_size(&self, node: NodeID) -> ClientSize {
        if !self.is_connected(node) {
            return ClientSize::default();
        }
        let styles = self.computed_styles();
        let value = |property: &str| styles.value_for(node, property);
        if matches!(value("display"), Some("none" | "inline")) {
            return ClientSize::default();
        }
        let length = |property: &str| value(property).and_then(parse_px).unwrap_or(0.0);
        let border_box = value("box-sizing") == Some("border-box");
        let axis = |size: &str, start: &str, end: &str| {
            let Some(size) = value(size).and_then(parse_px) else {
                return 0.0;
            };
            let client = if border_box {
                size - length(&format!("border-{start}-width"))
                    - length(&format!("border-{end}-width"))
            } else {
                size + length(&format!("padding-{start}")) + length(&format!("padding-{end}"))
            };
            client.max(0.0).round()
        };
        ClientSize {
            width: axis("width", "left", "right"),
            height: axis("height", "top", "bottom"),
        }
    }

    /// Implements the CSSOM View `Element.clientTop` getter for `node`.
    ///
    /// The result is the top border width in CSS pixels. Detached elements and
    /// elements without a supported CSS box return `0`, as required by
    /// CSSOM View. The Command Node layout bridge currently supports only
    /// absolute `px` border widths.
    pub fn client_top(&self, node: NodeID) -> f64 {
        let Some(_source) = &self.source_document else {
            return 0.0;
        };
        let styles = self.computed_styles();
        if !has_layout_box(self, node, &styles) {
            return 0.0;
        }
        style_px(&styles, node, "border-top-width").round()
    }

    /// Implements the CSSOM View `Element.clientLeft` getter for `node`.
    ///
    /// The value is the physical left border width in CSS pixels, rounded to
    /// an integer. Scrollbars are not yet modeled by the Command Node bridge,
    /// so no scrollbar width is added. Detached elements and elements without
    /// a supported layout box (`display: none` or `display: inline`) return
    /// `0`.
    pub fn client_left(&self, node: NodeID) -> f64 {
        let styles = self.computed_styles();
        if !has_layout_box(self, node, &styles) {
            return 0.0;
        }
        style_px(&styles, node, "border-left-width").round()
    }

    /// Implements the CSSOM View `Element.offsetHeight` getter for `node`.
    ///
    /// The result is the height of the supported first border box in CSS
    /// pixels, rounded to the nearest integer as required by CSSOM View.
    /// Detached elements and elements whose computed display is `none` or
    /// `inline` have no associated box and return `0`. The Command Node bridge
    /// does not yet model viewport scrolling or intrinsic/percentage layout,
    /// so those cases use the same supported absolute-pixel box model as
    /// `client_size`.
    pub fn offset_height(&self, node: NodeID) -> f64 {
        let Some(source) = &self.source_document else {
            return 0.0;
        };
        let styles = self.computed_styles();
        if !has_layout_box(self, node, &styles) {
            return 0.0;
        }
        border_box_height(source, &styles, node).round()
    }

    /// Returns the supported client-rect fragments for `node`.
    ///
    /// The result is the connected element's border box.  `display:none`,
    /// detached, and inline elements have no supported layout box and return
    /// an empty rectangle.  Absolute and relative `left`/`top` offsets are
    /// accumulated through element ancestors; normal-flow layout and viewport
    /// scrolling are not yet represented by the Command Node bridge.
    ///
    /// The Command Node layout bridge currently exposes one border-box
    /// fragment for connected block boxes. A zero-sized block still has a
    /// fragment, while detached, `display:none`, and unsupported inline boxes
    /// have no fragments.
    pub fn client_rects(&self, node: NodeID) -> Vec<BoundingClientRect> {
        if !self.is_connected(node) {
            return Vec::new();
        }
        let styles = self.computed_styles();
        let value = |id: NodeID, property: &str| styles.value_for(id, property);
        if matches!(value(node, "display"), Some("none" | "inline")) {
            return Vec::new();
        }

        let length =
            |id: NodeID, property: &str| value(id, property).and_then(parse_px).unwrap_or(0.0);
        let width = length(node, "width");
        let height = length(node, "height");
        let padding_width = length(node, "padding-left") + length(node, "padding-right");
        let padding_height = length(node, "padding-top") + length(node, "padding-bottom");
        let border_width = length(node, "border-left-width") + length(node, "border-right-width");
        let border_height = length(node, "border-top-width") + length(node, "border-bottom-width");
        let (width, height) = if value(node, "box-sizing") == Some("border-box") {
            (width.max(0.0), height.max(0.0))
        } else {
            (
                (width + padding_width + border_width).max(0.0),
                (height + padding_height + border_height).max(0.0),
            )
        };

        let mut x = 0.0;
        let mut y = 0.0;
        let mut current = Some(node);
        while let Some(id) = current {
            let position = value(id, "position");
            if matches!(position, Some("absolute" | "relative" | "fixed")) {
                x += length(id, "left");
                y += length(id, "top");
            }
            current = self
                .source_document
                .as_ref()
                .and_then(|document| document.get_node(id))
                .and_then(|data| data.get_parent())
                .filter(|parent| *parent != *self.source_document.as_ref().unwrap().get_root());
        }

        vec![BoundingClientRect {
            x,
            y,
            width,
            height,
        }]
    }

    /// Implements the CSSOM View bounding-box algorithm for the layout
    /// information available to script bindings.
    ///
    /// The bounding rectangle is the union of non-empty client-rect
    /// fragments. If every fragment is empty, the first fragment is returned;
    /// with no fragments, an all-zero rectangle is returned.
    pub fn bounding_client_rect(&self, node: NodeID) -> BoundingClientRect {
        let rects = self.client_rects(node);
        let Some(first) = rects.first().copied() else {
            return BoundingClientRect::default();
        };
        let non_empty = rects
            .iter()
            .copied()
            .filter(|rect| rect.width != 0.0 || rect.height != 0.0)
            .collect::<Vec<_>>();
        if non_empty.is_empty() {
            return first;
        }
        let left = non_empty
            .iter()
            .map(|rect| rect.x)
            .fold(f64::INFINITY, f64::min);
        let top = non_empty
            .iter()
            .map(|rect| rect.y)
            .fold(f64::INFINITY, f64::min);
        let right = non_empty
            .iter()
            .map(|rect| rect.right())
            .fold(f64::NEG_INFINITY, f64::max);
        let bottom = non_empty
            .iter()
            .map(|rect| rect.bottom())
            .fold(f64::NEG_INFINITY, f64::max);
        BoundingClientRect {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
        }
    }

    /// Implements the CSSOM View `Element.offsetTop` getter for `node`.
    ///
    /// The result is the first border box's vertical position in CSS pixels,
    /// relative to the padding edge of the element's offset parent. This
    /// Command Node implementation supports connected block boxes with
    /// absolute-pixel sizes and margins. Percentage, intrinsic, inline,
    /// `display: none`, transformed, and fully laid-out text geometry are not
    /// represented by the script-side layout model and therefore contribute
    /// no offset. The returned value is rounded to the integer required by
    /// CSSOM View; detached or boxless elements return `0`.
    pub(crate) fn offset_top(&self, node: NodeID) -> f64 {
        let Some(source) = &self.source_document else {
            return 0.0;
        };
        let styles = self.computed_styles();
        // CSSOM View explicitly defines body.offsetTop as zero, regardless of
        // the body's own box or position in the document.
        if source.get_node(node).is_some_and(|entry| {
            matches!(entry.get_kind(), NodeKind::Element(element) if element.get_name() == "body")
        }) {
            return 0.0;
        }
        if !has_layout_box(self, node, &styles) {
            return 0.0;
        }

        let position = styles.value_for(node, "position");
        if matches!(position, Some("absolute" | "fixed")) {
            // In this layout model top positions the margin box; offsetTop is
            // the border edge, so include the modeled top margin. For an
            // absolute box, top is already relative to its offset parent's
            // padding edge. Fixed boxes are relative to the initial viewport.
            return (style_px(&styles, node, "top") + style_px(&styles, node, "margin-top"))
                .round();
        }

        let offset_parent = offset_parent_node(source, &styles, node);
        let mut current = node;
        let mut top = 0.0;
        while let Some(parent) = source
            .get_node(current)
            .and_then(|entry| entry.get_parent())
        {
            top += child_flow_top(source, &styles, parent, current);
            if Some(parent) == offset_parent {
                break;
            }
            current = parent;
        }
        if position == Some("relative") {
            top += style_px(&styles, node, "top");
        }
        top.round()
    }

    /// Implements the CSSOM View `HTMLElement.offsetLeft` getter for `node`.
    ///
    /// The result is the first border box's horizontal position in CSS pixels,
    /// relative to the padding edge of the element's offset parent. This
    /// Command Node implementation supports connected block boxes with
    /// absolute-pixel sizes and margins. Percentage, intrinsic, inline,
    /// `display: none`, transformed, and fully laid-out text geometry are not
    /// represented by the script-side layout model and therefore contribute
    /// no offset. The returned value is rounded to the integer required by
    /// CSSOM View; detached, body, or boxless elements return `0`.
    pub(crate) fn offset_left(&self, node: NodeID) -> f64 {
        let Some(source) = &self.source_document else {
            return 0.0;
        };
        let styles = self.computed_styles();
        if is_body_element(source, node) || !has_layout_box(self, node, &styles) {
            return 0.0;
        }

        let position = styles.value_for(node, "position");
        if matches!(position, Some("fixed" | "absolute")) {
            return style_px(&styles, node, "left").round();
        }

        let offset_parent = offset_parent_node(source, &styles, node);
        let mut current = node;
        let mut left = 0.0;
        while let Some(parent) = source
            .get_node(current)
            .and_then(|entry| entry.get_parent())
        {
            left += child_flow_left(source, &styles, parent, current);
            if Some(parent) == offset_parent {
                break;
            }
            current = parent;
        }
        left.round()
    }

    /// Checks the DOM's pre-insertion validity for inserting `nodes` (plus
    /// new text nodes when `has_text`) into `parent`, ignoring `replaced`
    /// children that the operation removes.
    fn ensure_pre_insert_validity(
        &self,
        parent: NodeID,
        nodes: &[NodeID],
        has_text: bool,
        replaced: &[NodeID],
    ) -> Result<(), DomException> {
        let source = self
            .source_document
            .as_ref()
            .ok_or(DomException::NotFoundError)?;
        let parent_node = source.get_node(parent).ok_or(DomException::NotFoundError)?;
        let parent_is_document = match parent_node.get_kind() {
            NodeKind::Document => true,
            NodeKind::Element(_) | NodeKind::DocumentFragment => false,
            _ => return Err(DomException::HierarchyRequestError),
        };
        for node in nodes {
            let data = source.get_node(*node).ok_or(DomException::NotFoundError)?;
            let mut ancestor = Some(parent);
            while let Some(current) = ancestor {
                if current == *node {
                    log::debug!("insertion failed: node is an inclusive ancestor of the parent");
                    return Err(DomException::HierarchyRequestError);
                }
                ancestor = source.get_node(current).and_then(|data| data.get_parent());
            }
            match data.get_kind() {
                NodeKind::Element(_) | NodeKind::Comment(_) => {}
                NodeKind::Text(_) if !parent_is_document => {}
                NodeKind::Doctype(_) if parent_is_document => {}
                _ => return Err(DomException::HierarchyRequestError),
            }
        }
        if parent_is_document {
            if has_text {
                return Err(DomException::HierarchyRequestError);
            }
            let remaining_elements = parent_node
                .get_children()
                .iter()
                .filter(|child| !replaced.contains(child) && !nodes.contains(child))
                .filter(|child| {
                    matches!(
                        source.get_node(**child).map(|data| data.get_kind()),
                        Some(NodeKind::Element(_))
                    )
                })
                .count();
            let distinct_elements = {
                let mut seen = Vec::new();
                for node in nodes {
                    if !seen.contains(node)
                        && matches!(
                            source.get_node(*node).map(|data| data.get_kind()),
                            Some(NodeKind::Element(_))
                        )
                    {
                        seen.push(*node);
                    }
                }
                seen.len()
            };
            if remaining_elements + distinct_elements > 1 {
                log::debug!("insertion failed: document would have two element children");
                return Err(DomException::HierarchyRequestError);
            }
        }
        Ok(())
    }

    /// Creates text nodes for string inputs and returns the node list to
    /// insert, keeping only the last occurrence of a repeated node.
    fn materialize(&mut self, nodes: &[NodeInput]) -> Vec<NodeID> {
        let source = self.source_document.get_or_insert_with(HTMLDocument::new);
        let ids: Vec<NodeID> = nodes
            .iter()
            .map(|input| match input {
                NodeInput::Node(id) => *id,
                NodeInput::Text(text) => source.push_node(NodeKind::Text(text.clone())),
            })
            .collect();
        ids.iter()
            .enumerate()
            .filter(|(index, id)| !ids[index + 1..].contains(id))
            .map(|(_, id)| *id)
            .collect()
    }
}

fn split_inputs(nodes: &[NodeInput]) -> (Vec<NodeID>, bool) {
    let mut ids = Vec::new();
    let mut has_text = false;
    for input in nodes {
        match input {
            NodeInput::Node(id) => ids.push(*id),
            NodeInput::Text(_) => has_text = true,
        }
    }
    (ids, has_text)
}

/// Parses an absolute pixel length such as `12px`, `12.5px`, or `0`.
fn parse_px(value: &str) -> Option<f64> {
    let value = value.trim();
    if value == "0" {
        return Some(0.0);
    }
    value.strip_suffix("px")?.trim().parse().ok()
}

fn has_layout_box(document: &Document, node: NodeID, styles: &ComputedStyles) -> bool {
    document.is_connected(node)
        && !matches!(styles.value_for(node, "display"), Some("none" | "inline"))
}

fn style_px(styles: &ComputedStyles, node: NodeID, property: &str) -> f64 {
    styles
        .value_for(node, property)
        .and_then(parse_px)
        .unwrap_or(0.0)
}

fn offset_parent_node(
    source: &HTMLDocument,
    styles: &ComputedStyles,
    node: NodeID,
) -> Option<NodeID> {
    if styles.value_for(node, "position") == Some("fixed") {
        return None;
    }
    let mut current = source.get_node(node).and_then(|entry| entry.get_parent());
    while let Some(id) = current {
        if let Some(NodeKind::Element(element)) = source.get_node(id).map(|entry| entry.get_kind())
            && (styles
                .value_for(id, "position")
                .is_some_and(|value| !value.eq_ignore_ascii_case("static"))
                || element.get_name() == "body")
        {
            return Some(id);
        }
        current = source.get_node(id).and_then(|entry| entry.get_parent());
    }
    None
}

fn is_body_element(source: &HTMLDocument, node: NodeID) -> bool {
    matches!(
        source.get_node(node).map(|entry| entry.get_kind()),
        Some(NodeKind::Element(element)) if element.get_name() == "body"
    )
}

fn child_flow_top(
    source: &HTMLDocument,
    styles: &ComputedStyles,
    parent: NodeID,
    child: NodeID,
) -> f64 {
    let Some(parent_node) = source.get_node(parent) else {
        return 0.0;
    };
    let Some(position) = parent_node
        .get_children()
        .iter()
        .position(|candidate| *candidate == child)
    else {
        return 0.0;
    };
    let mut top = style_px(styles, child, "margin-top");
    for sibling in &parent_node.get_children()[..position] {
        if has_layout_box_for_tree(source, *sibling, styles)
            && styles.value_for(*sibling, "position") != Some("absolute")
            && styles.value_for(*sibling, "position") != Some("fixed")
        {
            top += style_px(styles, *sibling, "margin-top")
                + border_box_height(source, styles, *sibling)
                + style_px(styles, *sibling, "margin-bottom");
        }
    }
    top
}

fn child_flow_left(
    source: &HTMLDocument,
    styles: &ComputedStyles,
    parent: NodeID,
    child: NodeID,
) -> f64 {
    let Some(parent_node) = source.get_node(parent) else {
        return 0.0;
    };
    let Some(position) = parent_node
        .get_children()
        .iter()
        .position(|candidate| *candidate == child)
    else {
        return 0.0;
    };
    let mut left = style_px(styles, child, "margin-left");
    for sibling in &parent_node.get_children()[..position] {
        if has_layout_box_for_tree(source, *sibling, styles)
            && styles.value_for(*sibling, "position") != Some("absolute")
            && styles.value_for(*sibling, "position") != Some("fixed")
        {
            left += style_px(styles, *sibling, "margin-left")
                + border_box_width(source, styles, *sibling)
                + style_px(styles, *sibling, "margin-right");
        }
    }
    left
}

fn has_layout_box_for_tree(source: &HTMLDocument, node: NodeID, styles: &ComputedStyles) -> bool {
    source.get_node(node).is_some_and(|entry| {
        matches!(entry.get_kind(), NodeKind::Element(_))
            && !matches!(styles.value_for(node, "display"), Some("none" | "inline"))
    })
}

fn border_box_height(source: &HTMLDocument, styles: &css::ComputedStyles, node: NodeID) -> f64 {
    if !has_layout_box_for_tree(source, node, styles) {
        return 0.0;
    }
    let padding = style_px(styles, node, "padding-top") + style_px(styles, node, "padding-bottom");
    let borders =
        style_px(styles, node, "border-top-width") + style_px(styles, node, "border-bottom-width");
    let height = style_px(styles, node, "height");
    if styles.value_for(node, "box-sizing") == Some("border-box") {
        height
    } else {
        height + padding + borders
    }
}

fn border_box_width(source: &HTMLDocument, styles: &css::ComputedStyles, node: NodeID) -> f64 {
    if !has_layout_box_for_tree(source, node, styles) {
        return 0.0;
    }
    let padding = style_px(styles, node, "padding-left") + style_px(styles, node, "padding-right");
    let borders =
        style_px(styles, node, "border-left-width") + style_px(styles, node, "border-right-width");
    let width = style_px(styles, node, "width");
    if styles.value_for(node, "box-sizing") == Some("border-box") {
        width
    } else {
        width + padding + borders
    }
}

/// The first `<body>` element of a parsed document, in tree order.
fn find_body(source: &HTMLDocument) -> Option<NodeID> {
    let mut stack = vec![*source.get_root()];
    while let Some(id) = stack.pop() {
        let node = source.get_node(id)?;
        if let NodeKind::Element(element) = node.get_kind()
            && element.get_name() == "body"
        {
            return Some(id);
        }
        stack.extend(node.get_children().iter().rev().copied());
    }
    None
}

/// Copies node `id` of `from` and its descendants into `into`, appending the
/// copy to `parent`.
fn import_subtree(from: &HTMLDocument, into: &mut HTMLDocument, id: NodeID, parent: NodeID) {
    let Some(node) = from.get_node(id) else {
        return;
    };
    let copy = into.push_node(node.get_kind().clone());
    into.append_child(parent, copy);
    for child in node.get_children() {
        import_subtree(from, into, *child, copy);
    }
}

#[cfg(test)]
mod tests {
    use html::parse_raw_html;

    use super::*;

    fn document(markup: &str) -> Document {
        Document::from_html_document(&parse_raw_html(markup))
    }

    fn id(document: &Document, id: &str) -> NodeID {
        document.get_element_by_id(id).expect(id).node
    }

    fn child_ids(document: &Document, parent: NodeID) -> Vec<String> {
        let source = document.html_document().unwrap();
        source
            .get_node(parent)
            .unwrap()
            .get_children()
            .iter()
            .map(|child| match source.get_node(*child).unwrap().get_kind() {
                NodeKind::Element(element) => element
                    .get_attributes()
                    .iter()
                    .find(|attribute| attribute.get_name() == "id")
                    .map_or_else(String::new, |attribute| attribute.get_value().clone()),
                NodeKind::Text(text) => format!("#{text}"),
                _ => "?".to_owned(),
            })
            .collect()
    }

    #[test]
    fn query_selector_all_within_excludes_root_and_outside_elements() {
        let document = document(
            "<div id='root' class='x'><p class='x' id='a'><b class='x' id='b'></b></p></div>\
             <p class='x' id='outside'></p>",
        );
        let root = id(&document, "root");
        let matches = document.query_selector_all_within(root, ".x").unwrap();
        assert_eq!(matches, [id(&document, "a"), id(&document, "b")]);
        assert!(document.query_selector_all_within(root, "p >").is_err());
    }

    #[test]
    fn remove_child_requires_a_direct_child() {
        let mut document = document("<div id='p'><span id='c'><i id='g'></i></span></div>");
        let (parent, child, grandchild) =
            (id(&document, "p"), id(&document, "c"), id(&document, "g"));
        assert_eq!(
            document.remove_child(parent, grandchild),
            Err(DomException::NotFoundError)
        );
        assert_eq!(document.remove_child(parent, child), Ok(child));
        assert!(child_ids(&document, parent).is_empty());
        assert!(!document.is_connected(child));
    }

    #[test]
    fn replace_child_swaps_in_place_and_rejects_ancestors() {
        let mut document =
            document("<div id='p'><a id='one'></a><a id='two'></a></div><b id='new'></b>");
        let parent = id(&document, "p");
        let one = id(&document, "one");
        let new = id(&document, "new");
        assert_eq!(document.replace_child(parent, new, one), Ok(one));
        assert_eq!(child_ids(&document, parent), ["new", "two"]);
        assert!(!document.is_connected(one));
        assert_eq!(
            document.replace_child(new, parent, new),
            Err(DomException::HierarchyRequestError)
        );
        assert_eq!(
            document.replace_child(parent, one, one),
            Err(DomException::NotFoundError)
        );
    }

    #[test]
    fn replace_children_replaces_with_nodes_and_text() {
        let mut document = document("<div id='p'><a id='one'></a><a id='two'></a></div>");
        let parent = id(&document, "p");
        let two = id(&document, "two");
        document
            .replace_children(
                parent,
                &[
                    NodeInput::Text("hi".into()),
                    NodeInput::Node(two),
                    NodeInput::Text("bye".into()),
                ],
            )
            .unwrap();
        assert_eq!(child_ids(&document, parent), ["#hi", "two", "#bye"]);
        assert!(document.get_element_by_id("one").is_none());
        document.replace_children(parent, &[]).unwrap();
        assert!(child_ids(&document, parent).is_empty());
    }

    #[test]
    fn before_inserts_ahead_of_the_node_using_the_viable_previous_sibling() {
        let mut document =
            document("<div id='p'><a id='one'></a><a id='two'></a><a id='three'></a></div>");
        let parent = id(&document, "p");
        let one = id(&document, "one");
        let two = id(&document, "two");
        let three = id(&document, "three");
        document
            .before(three, &[NodeInput::Node(two), NodeInput::Text("t".into())])
            .unwrap();
        assert_eq!(child_ids(&document, parent), ["one", "two", "#t", "three"]);
        document.before(two, &[NodeInput::Node(three)]).unwrap();
        assert_eq!(child_ids(&document, parent), ["one", "three", "two", "#t"]);
        document.before(one, &[NodeInput::Node(one)]).unwrap();
        assert_eq!(child_ids(&document, parent), ["one", "three", "two", "#t"]);

        let mut detached = Document::new();
        let lonely = detached.create_element("p").unwrap().node;
        assert_eq!(
            detached.before(lonely, &[NodeInput::Text("x".into())]),
            Ok(())
        );
    }

    #[test]
    fn client_size_uses_px_sizes_and_padding_and_is_zero_otherwise() {
        let document = document(
            "<div id='box' style='width: 100px; height: 40px; padding: 5px 10px'></div>\
             <div id='bb' style='box-sizing: border-box; width: 100px; height: 50px; \
             border-left-width: 2px; border-right-width: 3px'></div>\
             <div id='auto'></div><span id='inline' style='display: inline; width: 10px'></span>\
             <div id='hidden' style='display: none; width: 10px'></div>",
        );
        assert_eq!(
            document.client_size(id(&document, "box")),
            ClientSize {
                width: 120.0,
                height: 50.0
            }
        );
        assert_eq!(
            document.client_size(id(&document, "bb")),
            ClientSize {
                width: 95.0,
                height: 50.0
            }
        );
        for zero in ["auto", "inline", "hidden"] {
            assert_eq!(
                document.client_size(id(&document, zero)),
                ClientSize::default(),
                "{zero}"
            );
        }
    }

    #[test]
    fn offset_height_uses_the_border_box_and_zeroes_boxless_elements() {
        let document = document(
            "<div id='box' style='height: 40px; padding: 5px; border-top-width: 2px; border-bottom-width: 3px'></div>\
             <div id='bb' style='box-sizing: border-box; height: 50px; padding: 5px; border-top-width: 2px; border-bottom-width: 3px'></div>\
             <div id='hidden' style='display: none; height: 10px'></div>\
             <span id='inline' style='display: inline; height: 10px'></span>",
        );
        assert_eq!(document.offset_height(id(&document, "box")), 55.0);
        assert_eq!(document.offset_height(id(&document, "bb")), 50.0);
        assert_eq!(document.offset_height(id(&document, "hidden")), 0.0);
        assert_eq!(document.offset_height(id(&document, "inline")), 0.0);
    }

    #[test]
    fn outer_html_serializes_the_element_and_its_subtree() {
        let document = document("<ul id='list'><li class='a'>x &amp; y</li></ul>");
        assert_eq!(
            document.outer_html(id(&document, "list")).as_deref(),
            Some("<ul id=\"list\"><li class=\"a\">x &amp; y</li></ul>")
        );
    }

    #[test]
    fn append_adds_nodes_and_text_and_moves_existing_children() {
        let mut document = document("<div id='p'><a id='one'></a></div><b id='two'></b>");
        let parent = id(&document, "p");
        let one = id(&document, "one");
        let two = id(&document, "two");
        document
            .append(
                parent,
                &[NodeInput::Text("hi".into()), NodeInput::Node(two)],
            )
            .unwrap();
        assert_eq!(child_ids(&document, parent), ["one", "#hi", "two"]);
        document.append(parent, &[NodeInput::Node(one)]).unwrap();
        assert_eq!(child_ids(&document, parent), ["#hi", "two", "one"]);
        document.append(parent, &[]).unwrap();
        assert_eq!(child_ids(&document, parent), ["#hi", "two", "one"]);
        assert_eq!(
            document.append(two, &[NodeInput::Node(parent)]),
            Err(DomException::HierarchyRequestError)
        );
    }
}
