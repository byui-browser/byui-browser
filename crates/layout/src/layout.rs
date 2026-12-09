//! The layout entry point.

use std::sync::Arc;

use html::{HTMLDocument, NodeID, NodeKind};

use crate::box_tree::{StyleMap, build_initial_containing_block, root_element};
use crate::{FontMetrics, ImageMetrics, LayoutBox, LayoutTree, NoImages, Size};

/// State shared by the layout algorithms.
pub(crate) struct Context<'a> {
    pub fonts: &'a dyn FontMetrics,
    /// The definite height of the containing block of the inline content
    /// being laid out, which percentage heights of atomic inlines (such as
    /// `<img style="max-height:100%">`) resolve against. `None` when
    /// indefinite or outside inline layout.
    pub inline_cb_height: std::cell::Cell<Option<f32>>,
}

/// Lays out `document` for a viewport of `viewport` CSS pixels.
///
/// `styles` comes from [`css::style_document`] for the same document, and
/// `fonts` must measure text the way the renderer will draw it.
///
/// Implemented (CSS 2.2 visual formatting model, with CSS Display 3 box
/// generation):
/// - Box generation from computed `display`: `none`, `contents`, `block`,
///   `inline`, `inline-block`, and `flow-root`. The root element is
///   blockified; inline runs beside blocks get anonymous block boxes; a block
///   inside an inline splits the inline.
/// - Block layout: `width`/`height`, `auto` margins and over-constraint
///   (§10.3.3), percentages, padding, and vertical margin collapsing between
///   siblings, parents and children, and through empty boxes (§8.3.1).
/// - Inline layout: white-space collapsing, wrapping at spaces, `<br>`, line
///   boxes sized by baseline alignment, and inline-blocks with shrink-to-fit
///   widths.
/// - Canvas background propagation from the root element or `body`
///   (CSS Backgrounds 3 §2.11.2).
///
/// `display:flex` and `display:inline-flex` (and the `-webkit-box` /
/// `-webkit-flex` aliases) support
/// `flex-direction:row|row-reverse|column|column-reverse`, `flex-wrap`,
/// `order`, `flex-basis`, `flex-grow`, `flex-shrink`, `gap`,
/// `justify-content`, `align-content`, and `align-items` / `align-self`
/// (`stretch`, `flex-start`/`start`, `flex-end`/`end`, `center`, their
/// `safe`/`unsafe` forms, and first/last `baseline`; baseline alignment
/// applies in rows and falls back to `flex-start` in columns). Anonymous
/// flex items for mixed text and full baseline-sharing groups are not
/// implemented.
/// `display: grid` and `inline-grid` follow CSS Grid Layout 1: track lists
/// with `fr`, `minmax()`, `fit-content()`, intrinsic sizes, `repeat()`
/// (including `auto-fill` / `auto-fit`) and named lines, named areas,
/// implicit tracks, sparse and `dense` auto-placement in either flow, line
/// and span placement, gaps, box alignment, absolutely positioned items
/// against their grid area, and the container's intrinsic sizes. See the
/// `grid` module for the algorithm and its limitations (no baseline
/// alignment, `subgrid`, or `masonry`).
/// - Tables (`display: table` and `inline-table`) follow the CSS 2.2 table
///   model with the automatic table layout algorithm: anonymous table boxes
///   for misplaced content, captions, header and footer groups, `colspan`
///   and `rowspan`, percentage, fixed, and content-sized columns, a
///   shrink-to-fit `auto` width, `border-spacing`, and cell
///   `vertical-align`. See the `table` module for its limitations
///   (collapsed borders are not merged, and `table-layout: fixed` uses the
///   automatic algorithm).
/// - The legacy `-webkit-left`, `-webkit-center`, and `-webkit-right` values
///   of `text-align`, which the user-agent style sheet uses for `<center>`
///   and `align` attributes, also align block-level children whose
///   horizontal margins are not `auto`.
///
/// Non-replaced boxes support `min-width`, `max-width`, `min-height`,
/// `max-height`, and `width: min-content`, `max-content`, and `fit-content`;
/// intrinsic sizing keywords on `height` and replaced boxes
/// are not implemented. Other supported properties are margins, padding,
/// `min-width`, `width`, `height`, `font-size`, `font-family`, `font-weight`,
/// `font-style`, `color`, `background-color`, the color and
/// gradient layers of `background`, and the `font` shorthand. `text-decoration`
/// paints simple text lines, `outline` paints a square outline without
/// changing layout, and `vertical-align` applies an approximate baseline
/// shift to inline boxes; unsupported properties use their initial values.
/// The font properties choose a face through [`FontMetrics::select_font`],
/// which measures each text run; when the face is lighter or more upright
/// than wanted, [`FontMetrics::font_synthesis`] marks the run for
/// synthetic bold or italic.
/// - Floats (`float: left|right`, CSS 2.2 §9.5): shrink-to-fit boxes placed
///   as high as possible and stacked beside or below earlier floats; line
///   boxes in the same block formatting context shorten beside them, and
///   formatting context roots grow to contain them (§10.6.7). `clear` is not
///   supported, and in-flow formatting context roots do not avoid floats.
/// - Positioning (`position` with `top`, `right`, `bottom`, `left`, and the
///   `inset` shorthand, CSS 2.2 §9.3 and §10.3.7/§10.6.4): `relative` shifts
///   a box after layout; `absolute` places it against the padding box of the
///   nearest positioned ancestor block box (or the viewport), falling back to
///   its static position for `auto` insets; `fixed` places it against the
///   viewport. `sticky` stays at its in-flow position. `z-index` orders
///   positioned boxes and flex items in stacking contexts; see
///   [`LayoutTree::paint_order`].
/// - Visual effects that never change layout: `opacity` (group opacity for
///   boxes; folded into the colors of inline boxes), `transform` with
///   `transform-origin` (2D; see [`Transform`](crate::Transform)), and
///   `overflow` clipping at the padding box. `scroll` and `auto` clip like
///   `hidden`; boxes do not scroll.
///
/// Border widths, colors, and styles paint on boxes. Min/max sizes apply to
/// replaced elements, ordinary blocks, and flex items on their main axis;
/// cross-axis flex item minimums and other `min-*`/`max-*` constraints are
/// incomplete.
/// `background-image` paints linear, radial, and conic gradients (and their
/// `repeating-` forms), `image-set()`, and `url()` layers, placed
/// by `background-size`, `background-position`, `background-repeat`,
/// `background-origin`, and `background-clip`; see
/// [`BackgroundLayer`](crate::BackgroundLayer). A `url()` layer draws the
/// picture `images` has under [`ImageKey::Src`](crate::ImageKey::Src) of its
/// URL text, so [`layout_document`] (which has no images) leaves it empty.
/// `cross-fade()`, `background-attachment`, and standards-complete
/// `vertical-align` are not implemented.
/// Content may overflow the viewport; the root box's rect stays viewport-sized.
///
/// This lays out without images: every `<img>` is treated as broken. Use
/// [`layout_document_with_images`] to size images by their natural size.
pub fn layout_document(
    document: &HTMLDocument,
    styles: &css::ComputedStyles,
    viewport: Size,
    fonts: &dyn FontMetrics,
) -> LayoutTree {
    layout_document_with_images(document, styles, viewport, fonts, &NoImages)
}

/// Lays out `document` like [`layout_document`], sizing replaced elements
/// with `images`.
///
/// Replaced elements are `<img>`, `<video>`, `<iframe>`, `<embed>`, and every
/// `<svg>` element that is not inside another SVG element. Video and frames
/// are placeholders: nothing is decoded or loaded, see [`crate::Embed`]. Each generates an atomic box of kind
/// [`crate::BoxKind::Replaced`] whose [`LayoutBox::image`] names the picture
/// to paint in its content box. Sizes follow CSS 2.2 §10.3.2, §10.4 and
/// §10.6.2: `width`/`height` (or the element's `width`/`height` attributes
/// when those are `auto`), the natural size and ratio from `images` (or, for
/// inline SVG, its `width`, `height`, and `viewBox` attributes), and
/// `min-*`/`max-*` sizes. A broken `<img>` with `alt` text and no specified
/// size is laid out as that text.
///
/// Limitations: `srcset`/`<picture>` are ignored, edge-offset three- and
/// four-component `object-position` values are unsupported, and `min-*`/`max-*`
/// sizes apply only to replaced elements.
pub fn layout_document_with_images(
    document: &HTMLDocument,
    styles: &css::ComputedStyles,
    viewport: Size,
    fonts: &dyn FontMetrics,
    images: &dyn ImageMetrics,
) -> LayoutTree {
    log::debug!(
        "layout pass start: viewport {}x{}",
        viewport.width,
        viewport.height
    );
    let root = root_element(document);
    if root.is_none() {
        log::debug!("document has no root element; laying out an empty canvas");
    }
    let style_map = StyleMap::new(document, styles, root, viewport, fonts, images);
    let icb = build_initial_containing_block(document, &style_map, images);
    let context = Context {
        fonts,
        inline_cb_height: std::cell::Cell::new(None),
    };
    let mut tree = LayoutTree {
        root: context.layout_initial_containing_block(&icb, viewport),
    };
    propagate_canvas_background(&mut tree, document, &style_map, root);
    if log::log_enabled!(log::Level::Debug) {
        log::debug!(
            "layout pass finished: {} boxes, content height {}",
            count_boxes(&tree.root),
            content_height(&tree.root)
        );
    }
    tree
}

/// Number of boxes in the subtree rooted at `layout_box`.
fn count_boxes(layout_box: &LayoutBox) -> usize {
    1 + layout_box.children.iter().map(count_boxes).sum::<usize>()
}

/// Bottom edge of the lowest box or line in the subtree, relative to the
/// subtree root's origin.
fn content_height(layout_box: &LayoutBox) -> f32 {
    let lines = layout_box
        .lines
        .iter()
        .map(|line| layout_box.rect.y + line.rect.bottom());
    let children = layout_box
        .children
        .iter()
        .map(|child| layout_box.rect.y + content_height(child));
    lines.chain(children).fold(layout_box.rect.height, f32::max)
}

/// Moves the root element's background color and layers to the canvas, or for HTML documents
/// `body`'s background when the root's is transparent. The element whose
/// background propagates no longer paints it itself.
fn propagate_canvas_background(
    tree: &mut LayoutTree,
    document: &HTMLDocument,
    styles: &StyleMap,
    root: Option<NodeID>,
) {
    let Some(root) = root else {
        return;
    };
    let has_background = |node: NodeID| {
        styles.get(node).is_some_and(|style| {
            style.background_color.is_some()
                || crate::background::has_image(&style.background_layers)
        })
    };
    let is_element = |node: NodeID, name: &str| {
        matches!(
            document.get_node(node).map(|node| node.get_kind()),
            Some(NodeKind::Element(element)) if element.get_name() == name
        )
    };
    let source = if has_background(root) {
        Some(root)
    } else if is_element(root, "html") {
        document
            .get_node(root)
            .into_iter()
            .flat_map(|node| node.get_children().iter().copied())
            .find(|child| is_element(*child, "body"))
            .filter(|body| has_background(*body))
    } else {
        None
    };
    let Some(source) = source else {
        return;
    };
    log::trace!("canvas background propagated from node {source:?}");
    if let Some(style) = styles.get(source) {
        tree.root.style.background_color = style.background_color;
        tree.root.style.background_layers = Arc::clone(&style.background_layers);
    }
    if let Some(layout_box) = find_box_mut(&mut tree.root, source) {
        layout_box.style.background_color = None;
        layout_box.style.background_layers = Arc::from(Vec::new());
    }
}

fn find_box_mut(layout_box: &mut LayoutBox, node: NodeID) -> Option<&mut LayoutBox> {
    if layout_box.node == Some(node) {
        return Some(layout_box);
    }
    layout_box
        .children
        .iter_mut()
        .find_map(|child| find_box_mut(child, node))
}
