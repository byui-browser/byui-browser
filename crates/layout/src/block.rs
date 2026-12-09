//! Block formatting: widths (CSS 2.2 §10.3), heights (§10.6), and margin
//! collapsing (§8.3.1).
//!
//! Every function returns fragments positioned relative to the border-box
//! origin of the box being laid out; the parent translates them into place.

use crate::box_tree::{BlockBox, BlockContents};
use crate::control::SELECT_ARROW_ROOM;
use crate::inline::{first_baseline, last_baseline};
use crate::layout::Context;
use std::sync::Arc;

use crate::positioned::{FloatContext, FloatScope, PendingAbsolute, relative_offset};
use crate::style::{BlockAlign, BoxSizing, ComputedStyle, Dimension, Position};
use crate::tree::{BoxKind, BoxStyle, LayoutBox, LineBox, LineFragment, Placement};
use crate::{Edges, Rect};

/// Adjoining vertical margins, collapsed as CSS 2.2 §8.3.1 describes: the
/// largest positive margin plus the most negative margin.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct CollapsibleMargin {
    positive: f32,
    negative: f32,
}

/// One flex line during `layout_flex`: a range of items (in sorted order)
/// plus its main-axis distribution and cross size.
struct FlexLine {
    range: std::ops::Range<usize>,
    auto_share: f32,
    leading: f32,
    extra_gap: f32,
    cross: f32,
}

impl CollapsibleMargin {
    pub(crate) fn new(margin: f32) -> Self {
        Self {
            positive: margin.max(0.0),
            negative: margin.min(0.0),
        }
    }

    pub(crate) fn adjoin(&mut self, other: Self) {
        self.positive = self.positive.max(other.positive);
        self.negative = self.negative.min(other.negative);
    }

    pub(crate) fn resolve(self) -> f32 {
        self.positive + self.negative
    }
}

/// The containing block a box is sized against (CSS 2.2 §10.1).
#[derive(Debug, Clone, Copy)]
pub(crate) struct ContainingBlock {
    pub width: f32,
    /// `None` when the height is not definite, which makes percentage
    /// heights behave as `auto` (CSS 2.2 §10.5).
    pub height: Option<f32>,
    /// How the containing block aligns block-level children narrower than
    /// it, from its legacy `-webkit-*` `text-align` value.
    pub block_align: BlockAlign,
}

impl ContainingBlock {
    /// A containing block `width` wide with an optional definite `height`
    /// that leaves block-level children to their margins.
    pub(crate) fn new(width: f32, height: Option<f32>) -> Self {
        Self {
            width,
            height,
            block_align: BlockAlign::Auto,
        }
    }
}

/// A laid-out block-level box together with the margins its parent collapses.
pub(crate) struct BlockResult {
    /// The fragment with its border box at the origin.
    pub fragment: LayoutBox,
    /// The collapsed margin above the border box, including child margins
    /// that collapsed through the top edge.
    pub margin_top: CollapsibleMargin,
    /// The collapsed margin below the border box, including child margins
    /// that collapsed through the bottom edge.
    pub margin_bottom: CollapsibleMargin,
    /// Whether the box's top and bottom margins are adjoining (an empty box
    /// that margins collapse through).
    pub collapses_through: bool,
    /// The `position: relative` offset to add once the box is placed.
    pub relative: (f32, f32),
    /// Absolutely positioned descendants this box does not contain, relative
    /// to its border-box origin.
    pub absolutes: Vec<PendingAbsolute>,
}

impl Context<'_> {
    /// Lays out a block-level, non-replaced box in normal flow. Widths follow
    /// CSS 2.2 §10.3.3 for left-to-right text.
    ///
    /// `floats` is the parent's float scope moved to where the box's top
    /// margin edge is expected; `None` lays the box out without floats.
    pub(crate) fn layout_block_level(
        &self,
        block: &BlockBox,
        cb: ContainingBlock,
        floats: Option<FloatScope<'_>>,
    ) -> BlockResult {
        let style = &block.style;
        let basis = Some(cb.width);
        let edge_basis = if style.writing_mode_vertical {
            cb.height
        } else {
            basis
        };
        let padding = style.outer_edges(edge_basis).horizontal();
        let margin_left = style.margin.left.resolve(edge_basis);
        let margin_right = style.margin.right.resolve(edge_basis);
        let used_width = match &block.contents {
            // A replaced box's width is never `auto` by now (CSS 2.2
            // §10.3.4): it comes from its natural size or ratio.
            BlockContents::Replaced(replaced) => {
                Some(replaced.used_size(style, basis, cb.height).0)
            }
            _ if crate::table::is_table(block) => Some(
                self.table_used_width(
                    block,
                    style.content_width(basis),
                    (cb.width - margin_left.unwrap_or(0.0) - margin_right.unwrap_or(0.0) - padding)
                        .max(0.0),
                ),
            ),
            _ => style
                .content_width(basis)
                .or_else(|| self.intrinsic_content_width(block, (cb.width - padding).max(0.0)))
                .or(self.control_size(block, basis, cb.height).width),
        };
        // Margins for a definite `width` (CSS 2.2 §10.3.3). A box whose
        // margins are both non-`auto` is aligned by its containing block's
        // legacy `-webkit-*` `text-align`, as `<center>` and `align`
        // require (HTML §15.3.3).
        let margins_for = |width: f32| -> (f32, f32) {
            let remaining = cb.width - padding - width;
            let fixed = margin_left.unwrap_or(0.0) + margin_right.unwrap_or(0.0);
            match (margin_left, margin_right) {
                _ if fixed + width + padding > cb.width => {
                    log::trace!(
                        "node {:?}: over-constrained width {width} in containing block {}; right margin absorbs the difference",
                        block.node,
                        cb.width
                    );
                    // Over-constrained with `auto` margins treated as 0:
                    // the right margin absorbs the difference.
                    let left = margin_left.unwrap_or(0.0);
                    (left, remaining - left)
                }
                (None, None) => {
                    log::trace!(
                        "node {:?}: auto left and right margins centered at {}",
                        block.node,
                        remaining / 2.0
                    );
                    (remaining / 2.0, remaining / 2.0)
                }
                (None, Some(right)) => (remaining - right, right),
                (Some(left), Some(right)) => {
                    let free = (remaining - left - right).max(0.0);
                    let shift = match cb.block_align {
                        BlockAlign::Center => free / 2.0,
                        BlockAlign::Right => free,
                        BlockAlign::Auto | BlockAlign::Left => 0.0,
                    };
                    (left + shift, remaining - left - shift)
                }
                (Some(left), None) => (left, remaining - left),
            }
        };
        let (mut left, mut width, mut right) = match used_width {
            None => {
                // `auto` margins become 0 and the width fills the rest.
                let left = margin_left.unwrap_or(0.0);
                let right = margin_right.unwrap_or(0.0);
                let width = (cb.width - left - right - padding).max(0.0);
                log::trace!(
                    "node {:?}: auto width resolved to {width} in containing block {}",
                    block.node,
                    cb.width
                );
                (left, width, cb.width - left - padding - width)
            }
            Some(width) => {
                let (left, right) = margins_for(width);
                (left, width, right)
            }
        };
        // CSS 2.2 §10.4: clamp to `max-width`, then `min-width`, and redo
        // the margins for the clamped width.
        let available = (cb.width - padding).max(0.0);
        let mut clamped = width;
        if let Some(max_width) = self.width_limit(block, style.max_width, basis, available) {
            clamped = clamped.min(max_width);
        }
        if let Some(min_width) = self.width_limit(block, style.min_width, basis, available) {
            clamped = clamped.max(min_width);
        }
        if clamped != width {
            width = clamped;
            (left, right) = margins_for(width);
        }
        let kind = if block.node.is_some() {
            BoxKind::Block
        } else {
            BoxKind::AnonymousBlock
        };
        let floats = floats.map(|floats| floats.offset(left, 0.0));
        self.layout_block_container(block, cb, kind, width, (left, right), floats)
    }

    /// Lays out an atomic inline-level block container (an inline-block):
    /// `auto` margins are zero and an `auto` width shrinks to fit
    /// (CSS 2.2 §10.3.9, §10.6.6).
    ///
    /// Percentage heights resolve against [`Context::inline_cb_height`],
    /// the height of the block container holding the line.
    pub(crate) fn layout_inline_block(&self, block: &BlockBox, cb_width: f32) -> BlockResult {
        let cb_height = self.inline_cb_height.get();
        self.layout_shrink_to_fit_in(block, cb_width, cb_height, BoxKind::InlineBlock)
    }

    /// Lays out a box whose `auto` margins are zero and whose `auto` width
    /// shrinks to fit, as inline-blocks and floats are (CSS 2.2 §10.3.5,
    /// §10.3.9).
    pub(crate) fn layout_shrink_to_fit(
        &self,
        block: &BlockBox,
        cb_width: f32,
        kind: BoxKind,
    ) -> BlockResult {
        self.layout_shrink_to_fit_in(block, cb_width, None, kind)
    }

    /// [`Self::layout_shrink_to_fit`] in a containing block whose height is
    /// `cb_height` when definite, for percentage heights.
    fn layout_shrink_to_fit_in(
        &self,
        block: &BlockBox,
        cb_width: f32,
        cb_height: Option<f32>,
        kind: BoxKind,
    ) -> BlockResult {
        let style = &block.style;
        let basis = Some(cb_width);
        let padding = style.outer_edges(basis).horizontal();
        let margin_left = style.margin.left.resolve_or_zero(basis);
        let margin_right = style.margin.right.resolve_or_zero(basis);
        let replaced_width = match &block.contents {
            BlockContents::Replaced(replaced) => {
                Some(replaced.used_size(style, basis, cb_height).0)
            }
            _ => None,
        };
        let table_width = crate::table::is_table(block).then(|| {
            self.table_used_width(
                block,
                style.content_width(basis),
                (cb_width - margin_left - margin_right - padding).max(0.0),
            )
        });
        let mut width = replaced_width
            .or(table_width)
            .or(style.content_width(basis))
            .or_else(|| {
                self.intrinsic_content_width(
                    block,
                    (cb_width - margin_left - margin_right - padding).max(0.0),
                )
            })
            .or(self.control_size(block, basis, None).width)
            .unwrap_or_else(|| {
            let (min_content, max_content) = self.intrinsic_content_sizes(block);
            let available = cb_width - margin_left - margin_right - padding;
            let width = max_content.min(available.max(min_content));
            log::trace!(
                "node {:?}: shrink-to-fit width {width} (min-content {min_content}, max-content {max_content}, available {available})",
                block.node
            );
            width
            });
        let available = (cb_width - margin_left - margin_right - padding).max(0.0);
        if let Some(max_width) = self.width_limit(block, style.max_width, basis, available) {
            width = width.min(max_width);
        }
        if let Some(min_width) = self.width_limit(block, style.min_width, basis, available) {
            width = width.max(min_width);
        }
        self.layout_block_container(
            block,
            ContainingBlock::new(cb_width, cb_height),
            kind,
            width,
            (margin_left, margin_right),
            None,
        )
    }

    /// Lays out a block container whose used content width and horizontal
    /// margins are already known, as for absolutely positioned boxes.
    pub(crate) fn layout_block_container_at(
        &self,
        block: &BlockBox,
        cb: ContainingBlock,
        content_width: f32,
        margins: (f32, f32),
    ) -> BlockResult {
        let kind = if block.node.is_some() {
            BoxKind::Block
        } else {
            BoxKind::AnonymousBlock
        };
        self.layout_block_container(block, cb, kind, content_width, margins, None)
    }

    /// Lays out the initial containing block: a viewport-sized block
    /// container that establishes the root block formatting context.
    pub(crate) fn layout_initial_containing_block(
        &self,
        block: &BlockBox,
        viewport: crate::Size,
    ) -> LayoutBox {
        let mut children = Vec::new();
        let mut lines = Vec::new();
        let mut float_context = FloatContext::default();
        let mut floats = FloatScope::new(&mut float_context);
        let absolutes = match &block.contents {
            BlockContents::Blocks(list) => {
                self.layout_flow(
                    list,
                    viewport.width,
                    Some(viewport.height),
                    block.style.block_align,
                    FlowEdges::isolated(),
                    &mut children,
                    &mut floats,
                )
                .absolutes
            }
            BlockContents::Inlines(items) => {
                let inline = self.layout_inline(items, &block.style, viewport.width, &mut floats);
                lines = inline.lines;
                children.extend(inline.floats);
                inline.absolutes
            }
            // The initial containing block is never generated by an element.
            BlockContents::Replaced(_) => Vec::new(),
        };
        let viewport_rect = Rect {
            x: 0.0,
            y: 0.0,
            width: viewport.width,
            height: viewport.height,
        };
        self.place_absolutes(absolutes, viewport_rect, true, &mut children);
        LayoutBox {
            kind: BoxKind::Viewport,
            node: None,
            rect: Rect {
                x: 0.0,
                y: 0.0,
                width: viewport.width,
                height: viewport.height,
            },
            margin: Edges::default(),
            padding: Edges::default(),
            style: box_style(&block.style),
            placement: Placement::InFlow,
            children,
            lines,
            select_arrow: false,
            image: None,
            control: None,
            embed: None,
        }
    }

    /// Lays out a block container once its used width and horizontal margins
    /// are known, computing its height (CSS 2.2 §10.6.3).
    fn layout_block_container(
        &self,
        block: &BlockBox,
        cb: ContainingBlock,
        kind: BoxKind,
        content_width: f32,
        (margin_left, margin_right): (f32, f32),
        floats: Option<FloatScope<'_>>,
    ) -> BlockResult {
        let kind = match block.contents {
            BlockContents::Replaced(_) => BoxKind::Replaced,
            _ => kind,
        };
        let style = &block.style;
        let basis = Some(cb.width);
        let edge_basis = if style.writing_mode_vertical {
            cb.height
        } else {
            basis
        };
        let padding = style.outer_edges(edge_basis);
        let margin_top = style.margin.top.resolve_or_zero(edge_basis);
        let margin_bottom = style.margin.bottom.resolve_or_zero(edge_basis);
        // Percentage heights resolve only against a definite containing block
        // height; otherwise they behave as `auto` (CSS 2.2 §10.5).
        let control = self.control_size(block, basis, cb.height);
        let specified_height = match &block.contents {
            BlockContents::Replaced(replaced) => {
                Some(replaced.used_size(style, basis, cb.height).1)
            }
            _ => style
                .content_height(basis, cb.height)
                .or(control.height)
                .or_else(|| {
                    (style.height == crate::style::Dimension::Auto)
                        .then(|| style.aspect_ratio.map(|ratio| content_width / ratio))
                        .flatten()
                }),
        };
        // A definite height is clamped by `max-height` and `min-height`
        // before children resolve percentages against it (CSS 2.2 §10.7).
        let specified_height = specified_height.map(|height| {
            if matches!(block.contents, BlockContents::Replaced(_)) {
                return height;
            }
            height
                .min(
                    style
                        .content_height_for(style.max_height, basis, cb.height)
                        .unwrap_or(f32::INFINITY),
                )
                .max(
                    style
                        .content_height_for(style.min_height, basis, cb.height)
                        .unwrap_or(0.0),
                )
        });

        let edges = FlowEdges {
            collapse_top: !block.establishes_bfc && padding.top == 0.0,
            collapse_bottom: !block.establishes_bfc
                && padding.bottom == 0.0
                && specified_height.is_none(),
            own_top: CollapsibleMargin::new(margin_top),
            own_bottom: CollapsibleMargin::new(margin_bottom),
        };
        let mut children = Vec::new();
        let mut lines = Vec::new();
        // A formatting context root keeps its floats to itself; any other
        // block container shares its parent's, from its content-box origin.
        let mut own_floats = FloatContext::default();
        let scope = match floats {
            Some(floats) if !block.establishes_bfc => floats,
            _ => FloatScope::new(&mut own_floats),
        };
        let mut floats = scope.offset(padding.left, padding.top);
        // Atomic inlines resolve percentage heights against this box's
        // definite height; anonymous blocks are skipped for that (CSS 2.2
        // §10.1), so they pass their containing block's on.
        let inline_cb_height = if block.node.is_none() {
            cb.height
        } else {
            specified_height
        };
        let outer_inline_cb_height = self.inline_cb_height.replace(inline_cb_height);
        let mut flow = match &block.contents {
            _ if crate::table::is_table(block) => {
                let (height, has_content, absolutes) =
                    self.layout_table(block, content_width, &mut children);
                FlowResult {
                    height,
                    margin_top: edges.own_top,
                    margin_bottom: edges.own_bottom,
                    has_content,
                    absolutes,
                }
            }
            BlockContents::Blocks(list) => {
                if matches!(
                    style.display,
                    crate::style::Display::Box {
                        inside: crate::style::DisplayInside::Flex,
                        ..
                    }
                ) {
                    // A flex container's own margins still collapse with
                    // its parent's and siblings' (CSS Flexbox 1 §3); only
                    // its items' margins stay inside.
                    FlowResult {
                        margin_top: edges.own_top,
                        margin_bottom: edges.own_bottom,
                        ..self.layout_flex(
                            list,
                            content_width,
                            specified_height,
                            style,
                            &mut children,
                        )
                    }
                } else if crate::grid::is_grid(style) {
                    // Like a flex container's, a grid container's margins
                    // collapse with its parent's (CSS Grid 1 §3).
                    FlowResult {
                        margin_top: edges.own_top,
                        margin_bottom: edges.own_bottom,
                        ..self.layout_grid(
                            list,
                            content_width,
                            specified_height,
                            grid_height_bounds(style, basis, cb.height),
                            style.padding.map(|v| v.resolve_or_zero(basis)),
                            style,
                            &mut children,
                        )
                    }
                } else {
                    self.layout_flow(
                        list,
                        content_width,
                        specified_height,
                        style.block_align,
                        edges,
                        &mut children,
                        &mut floats,
                    )
                }
            }
            // A grid container whose content is only inline-level wraps it
            // in anonymous grid items (CSS Grid 1 §6).
            BlockContents::Inlines(items) if crate::grid::is_grid(style) => {
                let list = crate::grid::anonymous_items(items, &block.style);
                FlowResult {
                    margin_top: edges.own_top,
                    margin_bottom: edges.own_bottom,
                    ..self.layout_grid(
                        &list,
                        content_width,
                        specified_height,
                        grid_height_bounds(style, basis, cb.height),
                        style.padding.map(|v| v.resolve_or_zero(basis)),
                        style,
                        &mut children,
                    )
                }
            }
            BlockContents::Inlines(items) if block.is_drop_down() => {
                // One unbroken line beside the arrow; text that doesn't fit
                // is clipped where the arrow area starts.
                let text_width = (content_width - SELECT_ARROW_ROOM).max(0.0);
                let (_, max_content) = self.inline_intrinsic_sizes(items, style);
                let inline =
                    self.layout_inline(items, style, text_width.max(max_content), &mut floats);
                lines = inline.lines;
                children.extend(inline.floats);
                self.clip_lines(&mut lines, text_width, content_width);
                FlowResult {
                    height: lines.last().map_or(0.0, |line| line.rect.bottom()),
                    margin_top: edges.own_top,
                    margin_bottom: edges.own_bottom,
                    has_content: !lines.is_empty(),
                    absolutes: inline.absolutes,
                }
            }
            BlockContents::Inlines(items) => {
                let inline = self.layout_inline(items, style, content_width, &mut floats);
                lines = inline.lines;
                children.extend(inline.floats);
                if lines.is_empty() && block.centers_lines {
                    // A single-line control with no text (an empty field or
                    // `<input type=button>`) keeps one empty strut line, so
                    // it is one line tall and has a baseline to align by.
                    let metrics = self
                        .fonts
                        .font_vertical_metrics(style.font, style.font_size);
                    lines.push(LineBox {
                        rect: Rect {
                            x: 0.0,
                            y: 0.0,
                            width: content_width,
                            height: metrics.ascent + metrics.descent + metrics.line_gap,
                        },
                        baseline: metrics.ascent + metrics.line_gap / 2.0,
                        fragments: Vec::new(),
                    });
                }
                if let Some(max_lines) = style.line_clamp
                    && lines.len() > max_lines
                {
                    self.clamp_lines(&mut lines, max_lines, content_width);
                }
                let height = lines.last().map_or(0.0, |line| line.rect.bottom());
                FlowResult {
                    height,
                    margin_top: edges.own_top,
                    margin_bottom: edges.own_bottom,
                    has_content: !lines.is_empty(),
                    absolutes: inline.absolutes,
                }
            }
            BlockContents::Replaced(_) => FlowResult {
                height: 0.0,
                margin_top: edges.own_top,
                margin_bottom: edges.own_bottom,
                has_content: true,
                absolutes: Vec::new(),
            },
        };
        self.inline_cb_height.set(outer_inline_cb_height);
        // A formatting context root's `auto` height grows to contain its
        // floats (CSS 2.2 §10.6.7).
        if block.establishes_bfc
            && let Some(bottom) = floats.bottom()
        {
            flow.height = flow.height.max(bottom);
        }
        if style.contain_size {
            // Size containment: `auto` height as if the box were empty.
            flow.height = 0.0;
        }
        let content_height = specified_height
            .unwrap_or(flow.height.max(control.min_height))
            .min(
                style
                    .content_height_for(style.max_height, basis, cb.height)
                    .unwrap_or(f32::INFINITY),
            )
            .max(
                style
                    .content_height_for(style.min_height, basis, cb.height)
                    .unwrap_or(0.0),
            );
        if specified_height.is_none() {
            log::trace!(
                "node {:?}: auto height resolved to {content_height}",
                block.node
            );
        }
        let collapses_through = !block.establishes_bfc
            && !flow.has_content
            && padding.vertical() == 0.0
            && content_height == 0.0;

        // A `<button>` laid out as a block container centers its contents
        // vertically when it is taller than they are, as browsers' anonymous
        // button content box does (HTML §15.5.13). Flex and grid buttons
        // align their items themselves.
        let centers_button = matches!(block.control, Some(crate::control::FormControl::Button))
            && !matches!(
                style.display,
                crate::style::Display::Box {
                    inside: crate::style::DisplayInside::Flex | crate::style::DisplayInside::Grid,
                    ..
                }
            );
        let child_offset = if centers_button {
            (content_height - flow.height) / 2.0
        } else {
            0.0
        };
        for child in &mut children {
            let positioned =
                child.placement == Placement::Absolute || child.placement == Placement::Fixed;
            let shift = if positioned { 0.0 } else { child_offset };
            child.translate(padding.left, padding.top + shift);
        }
        // Single-line controls center their text vertically (CSS Basic UI
        // leaves this to the user agent; Chrome centers it). In a box shorter
        // than its line the text overflows both edges equally and is clipped.
        let line_offset = if block.centers_lines || centers_button {
            (content_height - flow.height) / 2.0
        } else {
            0.0
        };
        for line in &mut lines {
            line.translate(padding.left, padding.top + line_offset);
        }
        // Text overflow is supported for left-to-right text runs. Atomic inline
        // content and bidi marker placement are not yet truncated.
        if style.clip_overflow && !block.clips_contents {
            let clip = Rect {
                x: padding.left,
                y: padding.top,
                width: content_width,
                height: content_height,
            };
            for line in &mut lines {
                for fragment in &mut line.fragments {
                    if let LineFragment::Text(text) = fragment
                        && style.ellipsis
                        && text.rect.right() > clip.right()
                    {
                        let marker = self.fonts.font_text_width(text.font, "…", text.font_size)
                            + text.letter_spacing;
                        let available = (clip.right() - text.rect.x - marker).max(0.0);
                        while !text.text.is_empty()
                            && self
                                .fonts
                                .font_text_width(text.font, &text.text, text.font_size)
                                + text.text.chars().count() as f32 * text.letter_spacing
                                > available
                        {
                            text.text.pop();
                        }
                        text.text.push('…');
                        text.rect.width =
                            self.fonts
                                .font_text_width(text.font, &text.text, text.font_size)
                                + text.text.chars().count() as f32 * text.letter_spacing;
                    }
                }
            }
            clip_text(&mut lines, clip);
        }
        if block.clips_contents {
            // Control text is clipped to the padding box, inside the borders.
            let border = style.borders.border_width;
            let clip = Rect {
                x: border.left,
                y: border.top,
                width: content_width + padding.horizontal() - border.horizontal(),
                height: content_height + padding.vertical() - border.vertical(),
            };
            clip_text(&mut lines, clip);
        }
        let mut absolutes = flow.absolutes;
        for absolute in &mut absolutes {
            absolute.translate(padding.left, padding.top);
        }
        let border_box = Rect {
            x: 0.0,
            y: 0.0,
            width: content_width + padding.horizontal(),
            height: content_height + padding.vertical(),
        };
        // A positioned box is the containing block of its absolutely
        // positioned descendants: its padding box (CSS 2.2 §10.1).
        if style.contains_absolute() && !absolutes.is_empty() {
            let b = style.borders.border_width;
            let padding_box = Rect {
                x: b.left,
                y: b.top,
                width: (border_box.width - b.horizontal()).max(0.0),
                height: (border_box.height - b.vertical()).max(0.0),
            };
            absolutes = self.place_absolutes(absolutes, padding_box, false, &mut children);
        }
        log::trace!(
            "laid out {kind:?} node {:?}: content {}x{}, margin top/bottom {margin_top}/{margin_bottom}, {} children, {} lines",
            block.node,
            content_width + padding.horizontal(),
            content_height + padding.vertical(),
            children.len(),
            lines.len()
        );
        BlockResult {
            fragment: LayoutBox {
                kind,
                node: block.node,
                rect: border_box,
                margin: Edges {
                    top: margin_top,
                    right: margin_right,
                    bottom: margin_bottom,
                    left: margin_left,
                },
                padding: style.padding.map(|v| v.resolve_or_zero(edge_basis)),
                style: control_box_style(block, style),
                placement: placement(style),
                children,
                lines,
                select_arrow: block.is_drop_down() && !style.appearance_none,
                image: match &block.contents {
                    BlockContents::Replaced(replaced) => replaced.key.clone(),
                    _ => None,
                },
                control: match &block.contents {
                    // `appearance: none` drops the native check mark / dot.
                    BlockContents::Replaced(replaced) if !style.appearance_none => replaced.control,
                    _ => None,
                },
                embed: match &block.contents {
                    BlockContents::Replaced(replaced) => replaced.embed,
                    _ => None,
                },
            },
            margin_top: flow.margin_top,
            margin_bottom: flow.margin_bottom,
            collapses_through,
            relative: relative_offset(style, cb),
            absolutes,
        }
    }

    /// Stacks block-level children vertically, collapsing adjoining margins.
    /// Fragments are pushed relative to the parent's content-box origin.
    ///
    /// Floats are placed in `floats` and absolutely positioned children are
    /// returned as pending, both at the position the next in-flow box would
    /// take.
    #[allow(clippy::too_many_arguments)]
    fn layout_flow(
        &self,
        list: &[BlockBox],
        content_width: f32,
        definite_height: Option<f32>,
        block_align: BlockAlign,
        edges: FlowEdges,
        children: &mut Vec<LayoutBox>,
        floats: &mut FloatScope<'_>,
    ) -> FlowResult {
        let cb = ContainingBlock {
            width: content_width,
            height: definite_height,
            block_align,
        };
        let mut margin_top = edges.own_top;
        let mut pending = CollapsibleMargin::default();
        let mut cursor = 0.0_f32;
        let mut has_content = false;
        let mut absolutes = Vec::new();
        for child in list {
            let still_collapsing_top = !has_content && edges.collapse_top;
            if child.style.is_out_of_flow() {
                let y = if still_collapsing_top {
                    0.0
                } else {
                    cursor + pending.resolve()
                };
                if child.style.is_floated() {
                    let (fragment, nested) = self.layout_float(child, content_width, floats, y);
                    children.push(fragment);
                    absolutes.extend(nested);
                } else {
                    absolutes.push(PendingAbsolute {
                        block: child.clone(),
                        x: 0.0,
                        y,
                    });
                }
                continue;
            }
            // Where the child's top border edge is expected, so floats can
            // be found before its own margins finish collapsing.
            let mut expected_y = if still_collapsing_top {
                0.0
            } else {
                let mut margin = pending;
                margin.adjoin(CollapsibleMargin::new(
                    child.style.margin.top.resolve_or_zero(Some(content_width)),
                ));
                cursor + margin.resolve()
            };
            // Clearance (CSS 2.2 §9.5.2): a box whose border edge would sit
            // beside a float it clears moves down to that float's bottom.
            let clearance = floats
                .clear_bottom(child.style.clear)
                .filter(|bottom| *bottom > expected_y);
            if let Some(bottom) = clearance {
                expected_y = bottom;
            }
            let result = self.layout_block_level(child, cb, Some(floats.reborrow(0.0, expected_y)));
            let y = if let Some(bottom) = clearance {
                log::trace!("child cleared floats; border edge placed at y {bottom}");
                // Clearance keeps the child's margins from collapsing with
                // the margins above it (and with the parent's top margin).
                has_content = true;
                cursor = bottom + result.fragment.rect.height;
                pending = result.margin_bottom;
                bottom
            } else if still_collapsing_top {
                log::trace!("child margin collapses with parent top margin");
                // Still adjoining the parent's top margin: the child's margins
                // collapse with it and the child sits at the content edge.
                margin_top.adjoin(result.margin_top);
                if result.collapses_through {
                    log::trace!("empty child: margins collapse through it");
                    margin_top.adjoin(result.margin_bottom);
                } else {
                    has_content = true;
                    cursor = result.fragment.rect.height;
                    pending = result.margin_bottom;
                }
                0.0
            } else {
                pending.adjoin(result.margin_top);
                let y = cursor + pending.resolve();
                log::trace!(
                    "sibling margins collapsed to {} before child at y {y}",
                    pending.resolve()
                );
                if result.collapses_through {
                    pending.adjoin(result.margin_bottom);
                } else {
                    has_content = true;
                    cursor = y + result.fragment.rect.height;
                    pending = result.margin_bottom;
                }
                y
            };
            let margin_left = result.fragment.margin.left;
            let (fragment, nested) = result.place(margin_left, y);
            children.push(fragment);
            absolutes.extend(nested);
        }
        if edges.collapse_bottom {
            let mut margin_bottom = pending;
            margin_bottom.adjoin(edges.own_bottom);
            FlowResult {
                height: cursor,
                margin_top,
                margin_bottom,
                has_content,
                absolutes,
            }
        } else {
            FlowResult {
                height: (cursor + pending.resolve()).max(0.0),
                margin_top,
                margin_bottom: edges.own_bottom,
                has_content,
                absolutes,
            }
        }
    }

    /// Lays out a flex container's items in row or column direction, in
    /// `order`-modified document order. `flex-wrap` breaks items into lines
    /// (a column wraps only with a definite height) and `align-content`
    /// distributes the lines. Baseline alignment is supported for the first
    /// and last line baselines; `wrap-reverse` mirrors cross-axis line order.
    ///
    /// Absolutely positioned children are not flex items; their static
    /// position is the container's content-box origin. `float` does not apply
    /// to flex items, so floated children are laid out as ordinary items.
    fn layout_flex(
        &self,
        list: &[BlockBox],
        width: f32,
        height: Option<f32>,
        style: &ComputedStyle,
        children: &mut Vec<LayoutBox>,
    ) -> FlowResult {
        let (absolute, items): (Vec<&BlockBox>, Vec<&BlockBox>) = list
            .iter()
            .partition(|item| item.style.is_absolutely_positioned());
        let mut absolutes = absolute
            .into_iter()
            .map(|block| PendingAbsolute {
                block: block.clone(),
                x: 0.0,
                y: 0.0,
            })
            .collect::<Vec<_>>();
        // Items are laid out in order-modified document order; the sort is
        // stable, so equal `order` values keep document order (§5.4).
        let mut list = items;
        list.sort_by_key(|item| item.style.order);
        if list.is_empty() {
            return FlowResult {
                height: 0.0,
                margin_top: CollapsibleMargin::default(),
                margin_bottom: CollapsibleMargin::default(),
                has_content: false,
                absolutes,
            };
        }
        // A row follows the inline axis, which is physical vertical in a
        // vertical writing mode; a column follows the horizontal block axis.
        let column = if style.writing_mode_vertical && !style.flex_column {
            true
        } else if style.writing_mode_vertical && style.flex_column {
            false
        } else {
            style.flex_column
        };
        let main_reverse = style.flex_main_reverse
            ^ (style.writing_mode_vertical && style.flex_column && style.writing_mode_vertical_rl)
            ^ (style.writing_mode_vertical && !style.flex_column && style.direction_rtl);
        // Reverse the physical cross axis for RTL columns and for the inline
        // direction of vertical-writing columns.
        let cross_reverse = if style.writing_mode_vertical {
            if style.flex_column {
                style.direction_rtl
            } else {
                style.writing_mode_vertical_rl
            }
        } else {
            column && style.direction_rtl
        };
        let cross_available = if column { width } else { height.unwrap_or(0.0) };
        let available = if column { height.unwrap_or(0.0) } else { width };
        // Percentages on margins and padding resolve against the containing
        // block's inline size. In vertical writing modes that is its physical
        // height, not its physical width. This basis is only for box edges;
        // the physical `width` property still resolves against width.
        let edge_basis = if style.writing_mode_vertical {
            height
        } else {
            Some(width)
        };
        // The gap between items on a line, and the gap between lines.
        let (main_gap, cross_gap) = if style.flex_column {
            (style.row_gap, style.column_gap)
        } else {
            (style.column_gap, style.row_gap)
        };
        // Each item's main-axis padding: free space is what is left after
        // the items' outer sizes, not just their content sizes.
        let main_padding = |item: &BlockBox| {
            let padding = item.style.outer_edges(edge_basis);
            if column {
                padding.vertical()
            } else {
                padding.horizontal()
            }
        };
        // The border-box height of an item laid out at its natural height,
        // converted to a content-box height.
        let natural_content_height = |item: &BlockBox| {
            let border_box = self
                .layout_block_level(item, ContainingBlock::new(width, None), None)
                .fragment
                .rect
                .height;
            (border_box - main_padding(item)).max(0.0)
        };
        // Content-box sizes along the main axis. `flex-basis`, like the main
        // size property, measures the box `box-sizing` selects.
        let basis = list
            .iter()
            .map(|item| {
                let basis_size = if column {
                    item.style
                        .content_height_for(item.style.flex_basis, Some(width), height)
                } else {
                    item.style
                        .content_width_for(item.style.flex_basis, Some(width))
                };
                basis_size.unwrap_or_else(|| {
                    if column {
                        item.style
                            .content_height(Some(width), height)
                            .unwrap_or_else(|| natural_content_height(item))
                    } else {
                        item.style
                            .content_width(Some(width))
                            .unwrap_or_else(|| self.intrinsic_content_sizes(item).1)
                    }
                })
            })
            .collect::<Vec<_>>();
        // Content-box minimum main sizes that shrinking never goes below.
        //
        // The automatic minimum (CSS Flexbox 1 §4.5) is the content size
        // suggestion, capped by a definite main size (the specified size
        // suggestion) and by the maximum main size. Scroll containers'
        // automatic minimum is zero; `overflow: clip` alone keeps it.
        let minimums = list
            .iter()
            .map(|item| {
                if column {
                    if item.style.min_height_auto {
                        if item.style.scroll_container {
                            return 0.0;
                        }
                        let specified = item.style.content_height(Some(width), height);
                        let maximum = item.style.content_height_for(
                            item.style.max_height,
                            Some(width),
                            height,
                        );
                        [specified, maximum]
                            .into_iter()
                            .flatten()
                            .fold(natural_content_height(item), f32::min)
                            .max(0.0)
                    } else {
                        item.style
                            .content_height_for(item.style.min_height, Some(width), height)
                            .unwrap_or(0.0)
                    }
                } else if item.style.min_width_auto {
                    if item.style.scroll_container {
                        return 0.0;
                    }
                    let specified = item.style.content_width(Some(width));
                    let maximum = item
                        .style
                        .content_width_for(item.style.max_width, Some(width));
                    [specified, maximum]
                        .into_iter()
                        .flatten()
                        .fold(self.intrinsic_content_sizes(item).0, f32::min)
                } else {
                    item.style
                        .content_width_for(item.style.min_width, Some(width))
                        .unwrap_or(0.0)
                }
                .max(0.0)
            })
            .collect::<Vec<_>>();
        // Content-box maximum main sizes (`max-height` or `max-width`).
        let maximums = list
            .iter()
            .map(|item| {
                if column {
                    item.style
                        .content_height_for(item.style.max_height, Some(width), height)
                } else {
                    item.style
                        .content_width_for(item.style.max_width, Some(width))
                }
                .unwrap_or(f32::INFINITY)
            })
            .collect::<Vec<_>>();
        // The hypothetical main size is the base size clamped by the min and
        // max main sizes (§9.2 step 3), and free space is measured from it.
        // The flex base sizes before clamping, which shrinking scales by.
        let flex_base = basis.clone();
        let basis = basis
            .into_iter()
            .zip(&minimums)
            .zip(&maximums)
            .map(|((base, minimum), maximum)| base.min(*maximum).max(*minimum))
            .collect::<Vec<_>>();
        // Fixed margins on the main axis take space; `auto` ones absorb free
        // space later (CSS Flexbox 1 §9.5, §8.1).
        let main_margins = |item: &BlockBox| {
            let margin = item.style.margin;
            let (start, end) = if column {
                (margin.top, margin.bottom)
            } else {
                (margin.left, margin.right)
            };
            start.resolve_or_zero(edge_basis) + end.resolve_or_zero(edge_basis)
        };
        // `auto` margins on the main axis share positive free space, which
        // then leaves nothing for `justify-content` (§8.1).
        let main_auto = |item: &BlockBox| {
            let margin = item.style.margin;
            let (mut start, mut end) = if column {
                (margin.top, margin.bottom)
            } else {
                (margin.left, margin.right)
            };
            if main_reverse {
                std::mem::swap(&mut start, &mut end);
            }
            (start == Dimension::Auto, end == Dimension::Auto)
        };
        let hypothetical_outer =
            |index: usize| basis[index] + main_padding(list[index]) + main_margins(list[index]);
        // A column only wraps when its height is definite; otherwise it has
        // no limit to break at and stays a single line.
        let wraps = style.flex_wrap && (!column || height.is_some());
        // Collect items into lines by their hypothetical outer main sizes
        // (§9.3). An item that does not fit starts a new line, but a line
        // always holds at least one item.
        let mut line_ranges: Vec<std::ops::Range<usize>> = Vec::new();
        let mut line_start = 0;
        let mut used = 0.0_f32;
        for index in 0..list.len() {
            let outer = hypothetical_outer(index);
            if wraps && index > line_start && used + main_gap + outer > available + 0.001 {
                line_ranges.push(line_start..index);
                line_start = index;
                used = outer;
            } else {
                used += if index > line_start { main_gap } else { 0.0 } + outer;
            }
        }
        line_ranges.push(line_start..list.len());
        // Resolve flexible lengths and main-axis distribution per line.
        let mut targets = vec![0.0_f32; list.len()];
        let mut flex_lines: Vec<FlexLine> = Vec::new();
        for range in line_ranges {
            let gaps = main_gap * (range.len() - 1) as f32;
            let extras: f32 = range
                .clone()
                .map(|i| main_padding(list[i]) + main_margins(list[i]))
                .sum();
            // A column with an indefinite height is as tall as its items'
            // hypothetical sizes (CSS Flexbox 1 §9.2, §9.7), so there is no
            // free space to grow into or shrink away: items keep their
            // hypothetical sizes instead of shrinking toward zero.
            let available = if column && height.is_none() {
                gaps + range.clone().map(hypothetical_outer).sum::<f32>()
            } else {
                available
            };
            let items: Vec<FlexFactors> = range
                .clone()
                .map(|i| FlexFactors {
                    base: flex_base[i],
                    hypothetical: basis[i],
                    grow: list[i].style.flex_grow,
                    shrink: list[i].style.flex_shrink,
                    min: minimums[i],
                    max: maximums[i],
                })
                .collect();
            let resolved = resolve_flexible_lengths(&items, available - gaps - extras);
            for (i, size) in range.clone().zip(resolved) {
                targets[i] = size;
            }
            let remaining = available
                - gaps
                - range
                    .clone()
                    .map(|i| targets[i] + main_padding(list[i]) + main_margins(list[i]))
                    .sum::<f32>();
            let auto_margins: usize = range
                .clone()
                .map(|i| {
                    let (start, end) = main_auto(list[i]);
                    usize::from(start) + usize::from(end)
                })
                .sum();
            let auto_share = if auto_margins > 0 && remaining > 0.0 {
                remaining / auto_margins as f32
            } else {
                0.0
            };
            let count = range.len() as f32;
            // `center` and `end` overflow both ways when the items do not
            // fit (unsafe alignment, the default); the `space-*` values fall
            // back to safe alignment at the start (CSS Box Alignment 3 §5.3,
            // §6.1).
            let (leading, extra_gap) = match style.flex_justify_content.as_str() {
                _ if auto_share > 0.0 => (0.0, 0.0),
                "center" => (remaining / 2.0, 0.0),
                "flex-end" | "end" => (remaining, 0.0),
                _ if remaining <= 0.0 => (0.0, 0.0),
                "space-between" if count > 1.0 => (0.0, remaining / (count - 1.0)),
                "space-around" => (remaining / (2.0 * count), remaining / count),
                "space-evenly" => (remaining / (count + 1.0), remaining / (count + 1.0)),
                _ => (0.0, 0.0),
            };
            flex_lines.push(FlexLine {
                range,
                auto_share,
                leading,
                extra_gap,
                cross: 0.0,
            });
        }
        let definite_cross = if column {
            Some(width)
        } else {
            style.content_height(Some(width), height)
        };
        // Each item's `align-self`, defaulting to the container's
        // `align-items`; `normal` acts as `stretch`. Baseline alignment
        // applies in rows, from each item's first or last line baseline; in
        // a column (whose cross axis is horizontal) it falls back to
        // `flex-start` (CSS Flexbox 1 §8.3).
        let alignment = |item: &BlockBox| -> &'static str {
            let own = item.style.flex_align_self.as_str();
            let value = if own == "auto" {
                style.flex_align_items.as_str()
            } else {
                own
            };
            match value {
                "center" => "center",
                "safe center" => "safe-center",
                "unsafe center" => "center",
                "flex-end" | "end" | "self-end" => "flex-end",
                "safe flex-end" | "safe end" => "safe-flex-end",
                "unsafe flex-end" | "unsafe end" => "flex-end",
                "safe start" | "unsafe start" | "safe self-start" | "unsafe self-start" => {
                    "flex-start"
                }
                "safe self-end" | "unsafe self-end" => {
                    if cross_reverse && column {
                        "flex-start"
                    } else {
                        "flex-end"
                    }
                }
                "left" if column && !cross_reverse => "flex-start",
                "right" if column && !cross_reverse => "flex-end",
                "left" if column && cross_reverse => "flex-end",
                "right" if column && cross_reverse => "flex-start",
                "baseline" if !column => "baseline",
                "first baseline" if !column => "first-baseline",
                "last baseline" if !column => "last-baseline",
                "flex-start" | "start" | "self-start" => "flex-start",
                "baseline" | "first baseline" | "last baseline" => "flex-start",
                _ => "stretch",
            }
        };
        // A flex item without an in-flow line box (for example a replaced or
        // empty item) synthesizes its baseline at its bottom border edge.
        let item_baseline = |result: &BlockResult, last: bool| {
            let baseline = if last {
                last_baseline(&result.fragment)
            } else {
                first_baseline(&result.fragment)
            };
            baseline.map_or(result.fragment.rect.height, |baseline| {
                baseline - result.fragment.rect.y
            })
        };
        let cross_auto = |item: &BlockBox| {
            let margin = item.style.margin;
            let (mut start, mut end) = if column {
                (margin.left, margin.right)
            } else {
                (margin.top, margin.bottom)
            };
            if cross_reverse {
                std::mem::swap(&mut start, &mut end);
            }
            (start == Dimension::Auto, end == Dimension::Auto)
        };

        // An item's used margins: its own, with `auto` as zero. Block layout
        // treats a flex item as over-constrained and stretches its end
        // margin, so the fragment's margins are not used here.
        let used_margins = |item: &BlockBox| {
            let margin = item.style.margin;
            crate::Edges {
                top: margin.top.resolve_or_zero(edge_basis),
                right: margin.right.resolve_or_zero(edge_basis),
                bottom: margin.bottom.resolve_or_zero(edge_basis),
                left: margin.left.resolve_or_zero(edge_basis),
            }
        };
        // Lays an item out at its main size `target` (a content size) and,
        // when given, a content-box cross size.
        let lay_out_item = |source: &BlockBox, target: f32, cross_size: Option<f32>| {
            let mut item = source.clone();
            let mut computed = (*item.style).clone();
            // Resolve edge percentages against the writing-mode-aware inline
            // basis before ordinary block layout consumes this flex item.
            // Auto margins stay auto so flex distribution can consume them.
            computed.padding = computed
                .padding
                .map(|value| Dimension::Px(value.resolve_or_zero(edge_basis)));
            computed.margin = computed.margin.map(|value| match value {
                Dimension::Auto => Dimension::Auto,
                value => Dimension::Px(value.resolve_or_zero(edge_basis)),
            });
            // `target` is a content size, whatever the item's `box-sizing`.
            // Convert the cross size to a content size too before switching
            // the item to `content-box`, so a border-box cross size keeps
            // its padding inside it.
            if computed.box_sizing == BoxSizing::BorderBox {
                if column {
                    if let Some(content) = computed.content_width(Some(width)) {
                        computed.width = Dimension::Px(content);
                    }
                } else if let Some(content) = computed.content_height(Some(width), height) {
                    computed.height = Dimension::Px(content);
                }
            }
            computed.box_sizing = BoxSizing::ContentBox;
            if column {
                computed.height = Dimension::Px(target);
                if let Some(cross) = cross_size {
                    computed.width = Dimension::Px(cross);
                }
            } else {
                computed.width = Dimension::Px(target);
                if let Some(cross) = cross_size {
                    computed.height = Dimension::Px(cross);
                }
            }
            item.style = std::rc::Rc::new(computed);
            let item_width = if column {
                width
            } else {
                target + item.style.outer_edges(edge_basis).horizontal()
            };
            self.layout_block_level(&item, ContainingBlock::new(item_width, height), None)
        };

        // Lay each item out at its main size. In a column, an item that is
        // not stretched and has an `auto` width shrinks to fit its content
        // instead of filling the line (§9.4, CSS Box Alignment 3 §6.2). In a
        // wrapping column it is measured that way too and stretched to its
        // line afterwards, since lines are as wide as their widest item.
        let mut results: Vec<BlockResult> = list
            .iter()
            .zip(&targets)
            .map(|(item, target)| {
                let shrink_cross = column
                    && item.style.width == Dimension::Auto
                    && (wraps
                        || alignment(item) != "stretch"
                        || cross_auto(item) != (false, false))
                    && !matches!(item.contents, BlockContents::Replaced(_));
                let cross_size = shrink_cross.then(|| {
                    let margins = item.style.margin.left.resolve_or_zero(edge_basis)
                        + item.style.margin.right.resolve_or_zero(edge_basis);
                    let edges = item.style.outer_edges(edge_basis).horizontal();
                    let (min_content, max_content) = self.intrinsic_content_sizes(item);
                    max_content
                        .min((width - margins - edges).max(0.0))
                        .max(min_content)
                });
                lay_out_item(item, *target, cross_size)
            })
            .collect();
        let outer_cross = |item: &BlockBox, result: &BlockResult| {
            let (margin, size) = (used_margins(item), result.fragment.rect);
            if column {
                size.width + margin.horizontal()
            } else {
                size.height + margin.vertical()
            }
        };
        // Each line's cross size: a single-line container's definite cross
        // size, or else its largest item (§9.4 steps 8 and 15).
        for line in &mut flex_lines {
            let content = line
                .range
                .clone()
                .map(|i| outer_cross(list[i], &results[i]))
                .fold(0.0_f32, f32::max);
            line.cross = match definite_cross {
                Some(cross) if !wraps => cross,
                _ => content,
            };
            // Baseline-aligned items form a baseline-sharing group. The line
            // must reserve the largest distance above the shared baseline and
            // the largest distance below it; using only the tallest item can
            // clip an item whose baseline is higher but whose descent is
            // larger.
            if !column {
                let (above, below) = line
                    .range
                    .clone()
                    .filter(|&i| {
                        matches!(
                            alignment(list[i]),
                            "baseline" | "first-baseline" | "last-baseline"
                        )
                    })
                    .map(|i| {
                        let result = &results[i];
                        let baseline = item_baseline(result, alignment(list[i]) == "last-baseline");
                        (baseline, (result.fragment.rect.height - baseline).max(0.0))
                    })
                    .fold(
                        (0.0_f32, 0.0_f32),
                        |(above, below), (item_above, item_below)| {
                            (above.max(item_above), below.max(item_below))
                        },
                    );
                line.cross = line.cross.max(above + below);
            }
        }
        // `align-content` distributes a multi-line container's free cross
        // space between its lines (§9.4 step 15, CSS Box Alignment 3 §5).
        // `wrap-reverse` swaps the cross start and end, so lines are placed
        // in reverse order and `flex-start`/`flex-end` trade places.
        let reverse = style.flex_wrap_reverse && wraps;
        let line_count = flex_lines.len() as f32;
        let (mut cross_lead, mut cross_between, mut cross_grow) = (0.0_f32, 0.0_f32, 0.0_f32);
        if wraps && let Some(container) = definite_cross {
            let total = flex_lines.iter().map(|line| line.cross).sum::<f32>()
                + cross_gap * (line_count - 1.0);
            let free = container - total;
            let align_content = match (style.flex_align_content.as_str(), reverse) {
                ("flex-start", true) => "flex-end",
                ("flex-end", true) => "flex-start",
                (value, _) => value,
            };
            match align_content {
                "normal" | "stretch" if free > 0.0 => cross_grow = free / line_count,
                "center" => cross_lead = free / 2.0,
                "flex-end" | "end" => cross_lead = free,
                _ if free <= 0.0 => {}
                "space-between" if line_count > 1.0 => cross_between = free / (line_count - 1.0),
                "space-around" => {
                    cross_lead = free / (2.0 * line_count);
                    cross_between = free / line_count;
                }
                "space-evenly" => {
                    cross_lead = free / (line_count + 1.0);
                    cross_between = free / (line_count + 1.0);
                }
                _ => {}
            }
        }
        for line in &mut flex_lines {
            line.cross += cross_grow;
        }
        // `stretch` items with an `auto` cross size and no `auto` cross
        // margins become as large as their line (§9.4 step 11). This applies
        // to both row and column flex directions; column flex items must not
        // rely on ordinary block auto-width resolution for this behavior.
        for line in &flex_lines {
            for i in line.range.clone() {
                let item = list[i];
                let cross_property = if column {
                    item.style.width
                } else {
                    item.style.height
                };
                if alignment(item) != "stretch"
                    || cross_property != Dimension::Auto
                    || cross_auto(item) != (false, false)
                {
                    continue;
                }
                let margin = used_margins(item);
                let edges = item.style.outer_edges(edge_basis);
                let rect = results[i].fragment.rect;
                let (margins, edges, current) = if column {
                    (margin.horizontal(), edges.horizontal(), rect.width)
                } else {
                    (margin.vertical(), edges.vertical(), rect.height)
                };
                let stretched = (line.cross - margins - edges).max(0.0);
                if (current - edges - stretched).abs() > 0.01 {
                    results[i] = lay_out_item(item, targets[i], Some(stretched));
                }
            }
        }

        let mut results: Vec<Option<BlockResult>> = results.into_iter().map(Some).collect();
        let mut placed_items: Vec<(usize, LayoutBox)> = Vec::with_capacity(list.len());
        let mut main_extent = 0.0_f32;
        let mut cross_cursor = cross_lead;
        let mut cross_end = 0.0_f32;
        let line_order: Vec<usize> = if reverse {
            (0..flex_lines.len()).rev().collect()
        } else {
            (0..flex_lines.len()).collect()
        };
        for line_index in line_order {
            let line = &flex_lines[line_index];
            let line_cross = line.cross;
            let line_cursor = if cross_reverse {
                cross_available - cross_cursor - line_cross
            } else {
                cross_cursor
            };
            let first_baseline_target = line
                .range
                .clone()
                .filter(|&i| matches!(alignment(list[i]), "baseline" | "first-baseline"))
                .filter_map(|i| {
                    results[i]
                        .as_ref()
                        .map(|result| item_baseline(result, false))
                })
                .fold(None, |current, value| {
                    Some(current.map_or(value, |current: f32| current.max(value)))
                });
            let last_baseline_target = line
                .range
                .clone()
                .filter(|&i| alignment(list[i]) == "last-baseline")
                .filter_map(|i| {
                    results[i]
                        .as_ref()
                        .and_then(|result| last_baseline(&result.fragment))
                })
                .fold(None, |current, value| {
                    Some(current.map_or(value, |current: f32| current.max(value)))
                });
            let mut cursor = line.leading;
            let last = line.range.end - 1;
            for i in line.range.clone() {
                let item = list[i];
                let mut result = results[i].take().expect("each flex item is placed once");
                let distributed_gap = if i < last { line.extra_gap } else { 0.0 };
                let margin = used_margins(item);
                result.fragment.margin = margin;
                let size = result.fragment.rect;
                let (outer_cross, cross_margin_start) = if column {
                    (size.width + margin.horizontal(), margin.left)
                } else {
                    (size.height + margin.vertical(), margin.top)
                };
                // Negative when the item is larger than the line: `center`
                // and `end` then overflow both ways or upward (unsafe
                // alignment). In a `wrap-reverse` container the cross start
                // is the far side, so start and end alignment trade places.
                let cross_free = line_cross - outer_cross;
                let aligned = match (alignment(item), reverse) {
                    ("center", _) => cross_free / 2.0,
                    ("safe-center", _) => (cross_free / 2.0).max(0.0),
                    ("baseline" | "first-baseline", _) => first_baseline_target
                        .map(|target| target - item_baseline(&result, false))
                        .unwrap_or(0.0),
                    ("last-baseline", _) => last_baseline_target
                        .map(|target| target - item_baseline(&result, true))
                        .unwrap_or(0.0),
                    ("safe-flex-end", false) if cross_free > 0.0 => cross_free,
                    ("safe-flex-end", _) => 0.0,
                    ("flex-end", false) | (_, true)
                        if alignment(item) != "flex-end" && alignment(item) != "safe-flex-end" =>
                    {
                        if reverse {
                            cross_free
                        } else {
                            0.0
                        }
                    }
                    ("flex-end", false) => cross_free,
                    _ => 0.0,
                };
                let logical_offset = match cross_auto(item) {
                    (true, true) => cross_free.max(0.0) / 2.0,
                    (true, false) => cross_free.max(0.0),
                    (false, true) => 0.0,
                    (false, false) => aligned,
                };
                let cross_offset = if cross_reverse {
                    line_cross - outer_cross - logical_offset + cross_margin_start + line_cursor
                } else {
                    logical_offset + cross_margin_start + line_cursor
                };
                let (start_auto, end_auto) = main_auto(item);
                let before = if start_auto { line.auto_share } else { 0.0 };
                let after = if end_auto { line.auto_share } else { 0.0 };
                let (mut fragment, nested) = if column {
                    let main_position = if main_reverse {
                        available - cursor - before - margin.bottom - size.height
                    } else {
                        cursor + before + margin.top
                    };
                    let placed = result.place(cross_offset, main_position);
                    cursor += before
                        + size.height
                        + margin.vertical()
                        + after
                        + main_gap
                        + distributed_gap;
                    placed
                } else {
                    let main_position = if main_reverse {
                        available - cursor - before - margin.right - size.width
                    } else {
                        cursor + before + margin.left
                    };
                    let placed = result.place(main_position, cross_offset);
                    cursor += before
                        + size.width
                        + margin.horizontal()
                        + after
                        + main_gap
                        + distributed_gap;
                    placed
                };
                if fragment.placement == Placement::Float {
                    fragment.placement = Placement::InFlow;
                }
                placed_items.push((i, fragment));
                absolutes.extend(nested);
            }
            main_extent = main_extent.max(cursor - main_gap);
            cross_end = cross_cursor + line_cross;
            cross_cursor += line_cross + cross_gap + cross_between;
        }
        // Fragments follow order-modified document order whichever way the
        // lines were stacked.
        placed_items.sort_by_key(|(index, _)| *index);
        children.extend(placed_items.into_iter().map(|(_, fragment)| fragment));
        FlowResult {
            height: if column {
                main_extent
            } else {
                cross_end.max(definite_cross.unwrap_or(0.0))
            },
            margin_top: CollapsibleMargin::default(),
            margin_bottom: CollapsibleMargin::default(),
            has_content: true,
            absolutes,
        }
    }

    /// The min-content and max-content widths of a block container's content
    /// box (CSS Sizing 3 §5).
    pub(crate) fn intrinsic_content_sizes(&self, block: &BlockBox) -> (f32, f32) {
        if block.style.contain_size {
            return (0.0, 0.0);
        }
        if let Some(width) = self.control_size(block, None, None).width {
            return (width, width);
        }
        if crate::table::is_table(block) {
            return self.table_intrinsic_sizes(block);
        }
        let physical_column = if block.style.writing_mode_vertical {
            !block.style.flex_column
        } else {
            block.style.flex_column
        };
        let row_flex = !physical_column
            && matches!(
                block.style.display,
                crate::style::Display::Box {
                    inside: crate::style::DisplayInside::Flex,
                    ..
                }
            );
        match &block.contents {
            BlockContents::Blocks(list) if crate::grid::is_grid(&block.style) => {
                self.grid_intrinsic_sizes(list, &block.style)
            }
            BlockContents::Inlines(items) if crate::grid::is_grid(&block.style) => {
                let list = crate::grid::anonymous_items(items, &block.style);
                self.grid_intrinsic_sizes(&list, &block.style)
            }
            // A single-line row flex container places its items side by
            // side, so its intrinsic widths are the sums of theirs plus the
            // gaps (CSS Flexbox 1 §9.9.1).
            BlockContents::Blocks(list) if row_flex => {
                let items: Vec<(f32, f32)> = list
                    .iter()
                    .filter(|child| !child.style.is_absolutely_positioned())
                    .map(|child| self.intrinsic_outer_sizes(child))
                    .collect();
                let gaps = block.style.column_gap * items.len().saturating_sub(1) as f32;
                let max_content = gaps + items.iter().map(|(_, max)| max).sum::<f32>();
                // A wrapping container can break between any two items, so
                // its min-content is its largest item's (§9.9.1).
                let min_content = if block.style.flex_wrap {
                    items.iter().map(|(min, _)| *min).fold(0.0_f32, f32::max)
                } else {
                    gaps + items.iter().map(|(min, _)| min).sum::<f32>()
                };
                (min_content, max_content)
            }
            BlockContents::Blocks(list) => list
                .iter()
                .filter(|child| !child.style.is_absolutely_positioned())
                .map(|child| self.intrinsic_outer_sizes(child))
                .fold((0.0_f32, 0.0_f32), |(min, max), (child_min, child_max)| {
                    (min.max(child_min), max.max(child_max))
                }),
            BlockContents::Inlines(items) => self.inline_intrinsic_sizes(items, &block.style),
            BlockContents::Replaced(replaced) => {
                // Percentages and `auto` resolve against an indefinite
                // containing block when measuring intrinsic sizes.
                let width = replaced.used_size(&block.style, None, None).0;
                // A percentage `max-width` makes the box compressible: its
                // min-content contribution is zero (CSS Sizing 3 §5.2.2), so a
                // shrinking container scales it. Percentage widths are not
                // treated so yet, which keeps fixed-size icon wrappers in flex
                // rows at their width.
                let relative = |size: Dimension| {
                    matches!(
                        size,
                        Dimension::Percent(_) | Dimension::Calc { .. } | Dimension::Expr(_)
                    )
                };
                let compressible = relative(block.style.max_width);
                (if compressible { 0.0 } else { width }, width)
            }
        }
    }

    /// Resolves intrinsic width keywords in `width` for a non-replaced box.
    fn intrinsic_content_width(&self, block: &BlockBox, available: f32) -> Option<f32> {
        self.intrinsic_width_for(block, block.style.width, available)
    }

    /// The used content-box width for a `min-width` or `max-width` value
    /// `size`, resolving intrinsic keywords against the box's contents and
    /// lengths and percentages against `basis`. `None` means no limit.
    fn width_limit(
        &self,
        block: &BlockBox,
        size: Dimension,
        basis: Option<f32>,
        available: f32,
    ) -> Option<f32> {
        match size {
            Dimension::MinContent | Dimension::MaxContent | Dimension::FitContent => {
                self.intrinsic_width_for(block, size, available)
            }
            _ => block.style.content_width_for(size, basis),
        }
    }

    /// Resolves an intrinsic width keyword `size` for a non-replaced box;
    /// `None` when `size` is not one.
    fn intrinsic_width_for(
        &self,
        block: &BlockBox,
        size: Dimension,
        available: f32,
    ) -> Option<f32> {
        if matches!(block.contents, BlockContents::Replaced(_))
            || !matches!(
                size,
                Dimension::MinContent | Dimension::MaxContent | Dimension::FitContent
            )
        {
            return None;
        }
        let (min_content, max_content) = self.intrinsic_content_sizes(block);
        match size {
            Dimension::MinContent => Some(min_content),
            Dimension::MaxContent => Some(max_content),
            Dimension::FitContent => Some(max_content.min(available.max(min_content))),
            _ => None,
        }
    }

    /// The min-content and max-content contributions of a box: its intrinsic
    /// content size, or its fixed `width`, clamped by fixed `min-width` and
    /// `max-width`, plus horizontal margins, borders, and padding.
    /// Percentages and `auto` count as zero here.
    pub(crate) fn intrinsic_outer_sizes(&self, block: &BlockBox) -> (f32, f32) {
        let style = &block.style;
        let fixed = |value: Dimension| match value {
            Dimension::Px(px) => px,
            _ => 0.0,
        };
        let outer = style.borders.border_width.horizontal()
            + fixed(style.padding.left)
            + fixed(style.padding.right)
            + fixed(style.margin.left)
            + fixed(style.margin.right);
        let (min, max) = match style.width {
            Dimension::Px(_) => {
                let width = style.content_width(None).unwrap_or(0.0);
                (width, width)
            }
            _ => self.intrinsic_content_sizes(block),
        };
        // Fixed `min-width` and `max-width` clamp the contributions, with the
        // minimum winning (CSS Sizing 3 §5.2, CSS 2.2 §10.4).
        let clamp = |size: f32| {
            let size = match style.max_width {
                Dimension::Px(_) => style
                    .content_width_for(style.max_width, None)
                    .map_or(size, |limit| size.min(limit)),
                _ => size,
            };
            match style.min_width {
                Dimension::Px(_) => style
                    .content_width_for(style.min_width, None)
                    .map_or(size, |limit| size.max(limit)),
                _ => size,
            }
        };
        (clamp(min) + outer, clamp(max) + outer)
    }
}

/// How a block container's edges interact with its children's margins.
#[derive(Debug, Clone, Copy)]
struct FlowEdges {
    /// The first child's top margin adjoins the container's top margin.
    collapse_top: bool,
    /// The last child's bottom margin adjoins the container's bottom margin.
    collapse_bottom: bool,
    own_top: CollapsibleMargin,
    own_bottom: CollapsibleMargin,
}

impl FlowEdges {
    /// Edges of a formatting context root with no margins of its own.
    fn isolated() -> Self {
        Self {
            collapse_top: false,
            collapse_bottom: false,
            own_top: CollapsibleMargin::default(),
            own_bottom: CollapsibleMargin::default(),
        }
    }
}

/// The result of laying out a block container's contents.
pub(crate) struct FlowResult {
    /// Height of the content from its top edge to the last child's bottom
    /// border edge, plus that child's margin when it does not collapse
    /// through the bottom.
    pub height: f32,
    pub margin_top: CollapsibleMargin,
    pub margin_bottom: CollapsibleMargin,
    /// Whether any in-flow child or line box keeps margins from collapsing
    /// through the container.
    pub has_content: bool,
    /// Absolutely positioned boxes found in the content, relative to the
    /// content-box origin.
    pub absolutes: Vec<PendingAbsolute>,
}

/// A grid container's definite minimum and maximum content heights, which
/// bound its rows when its own height is `auto`.
fn grid_height_bounds(
    style: &ComputedStyle,
    basis: Option<f32>,
    cb_height: Option<f32>,
) -> (Option<f32>, Option<f32>) {
    let min = style
        .content_height_for(style.min_height, basis, cb_height)
        .filter(|min| *min > 0.0);
    let max = style.content_height_for(style.max_height, basis, cb_height);
    (min, max)
}

/// The fragment placement for a box with `style`.
pub(crate) fn placement(style: &ComputedStyle) -> Placement {
    match style.position {
        Position::Relative => Placement::Relative,
        Position::Sticky => Placement::Sticky,
        Position::Absolute => Placement::Absolute,
        Position::Fixed => Placement::Fixed,
        Position::Static if style.is_floated() => Placement::Float,
        Position::Static => Placement::InFlow,
    }
}

/// Clips every text run in `lines`, including those of nested inline
/// boxes, to `clip`, intersecting with any clip a run already has.
fn clip_text(lines: &mut [LineBox], clip: Rect) {
    for line in lines {
        for fragment in &mut line.fragments {
            if let LineFragment::Text(text) = fragment {
                text.clip = Some(match text.clip {
                    Some(inner) => intersect(inner, clip),
                    None => clip,
                });
            }
        }
    }
}

/// The overlap of two rectangles; empty (zero-sized) when they are apart.
fn intersect(a: Rect, b: Rect) -> Rect {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    Rect {
        x,
        y,
        width: (a.right().min(b.right()) - x).max(0.0),
        height: (a.bottom().min(b.bottom()) - y).max(0.0),
    }
}

/// The paint style of `block`: [`box_style`], marked to draw the native
/// form-control frame when `block` is a text field, text area, drop-down,
/// or button with its native appearance (see
/// [`ComputedStyle::native_appearance`] and
/// [`BoxStyle::native_control_frame`]).
fn control_box_style(block: &BlockBox, style: &ComputedStyle) -> BoxStyle {
    let mut paint = box_style(style);
    paint.native_control_frame = block.control.is_some() && style.native_appearance;
    paint
}

pub(crate) fn box_style(style: &ComputedStyle) -> BoxStyle {
    BoxStyle {
        hidden: style.hidden,
        cursor: style.cursor.clone(),
        user_select: style.user_select.clone(),
        background_color: style.background_color,
        background_layers: Arc::clone(&style.background_layers),
        background_color_clip: style.background_color_clip,
        text_color: style.color,
        border_width: style.borders.border_width,
        border_color: style.borders.border_color,
        border_style: style.borders.border_style.clone(),
        outline_color: style.outline_color,
        outline_width: style.outline_width,
        outline_offset: style.outline_offset,
        outline_style: style.outline_style.clone(),
        border_radius: style.border_radius,
        box_shadow: Arc::clone(&style.box_shadow),
        opacity: style.opacity,
        backdrop_blur: style.backdrop_blur,
        transform: style.transform.clone(),
        z_index: style
            .z_index
            .filter(|_| style.is_positioned() || style.flex_item),
        paints_atomically: style.grid_item,
        clip_x: style.clip_x,
        clip_y: style.clip_y,
        contains_absolute: style.contain_layout || style.contain_paint,
        webkit_overflow_scrolling_touch: style.webkit_overflow_scrolling_touch,
        native_control_frame: false,
        object_fit: style.object_fit,
        object_position: style.object_position,
    }
}

/// One flex item's sizes and factors for [`resolve_flexible_lengths`], all
/// content-box main sizes in CSS pixels.
#[derive(Debug, Clone, Copy)]
struct FlexFactors {
    /// The flex base size, before min/max clamping.
    base: f32,
    /// The hypothetical main size: `base` clamped by `min` and `max`.
    hypothetical: f32,
    grow: f32,
    shrink: f32,
    min: f32,
    max: f32,
}

/// Resolves the main sizes of one flex line's items (CSS Flexbox 1 §9.7):
/// free space is distributed by the grow or shrink factors, and items that
/// a min or max size stops are frozen there while the rest of the space is
/// distributed again among the others.
///
/// `available` is the space for the items' content boxes: the line's inner
/// main size less gaps, padding, borders, and fixed margins.
fn resolve_flexible_lengths(items: &[FlexFactors], available: f32) -> Vec<f32> {
    let used: f32 = items.iter().map(|item| item.hypothetical).sum();
    let growing = used < available;
    let mut target: Vec<f32> = items.iter().map(|item| item.hypothetical).collect();
    let mut frozen: Vec<bool> = items
        .iter()
        .map(|item| {
            let factor = if growing { item.grow } else { item.shrink };
            factor <= 0.0
                || (growing && item.base > item.hypothetical)
                || (!growing && item.base < item.hypothetical)
        })
        .collect();
    let initial_free = available
        - items
            .iter()
            .zip(&frozen)
            .map(|(item, &frozen)| if frozen { item.hypothetical } else { item.base })
            .sum::<f32>();
    // Each pass freezes at least one item, so this ends.
    for _ in 0..=items.len() {
        if frozen.iter().all(|&frozen| frozen) {
            break;
        }
        let mut free = available
            - items
                .iter()
                .enumerate()
                .map(|(i, item)| if frozen[i] { target[i] } else { item.base })
                .sum::<f32>();
        let factors: f32 = items
            .iter()
            .zip(&frozen)
            .filter(|(_, frozen)| !**frozen)
            .map(|(item, _)| if growing { item.grow } else { item.shrink })
            .sum();
        // Factors summing below 1 take only that share of the space.
        if factors < 1.0 {
            let share = initial_free * factors;
            if share.abs() < free.abs() {
                free = share;
            }
        }
        let scaled: f32 = items
            .iter()
            .zip(&frozen)
            .filter(|(_, frozen)| !**frozen)
            .map(|(item, _)| item.shrink * item.base.max(0.0))
            .sum();
        let mut violation = 0.0;
        let mut clamped = vec![0_i8; items.len()];
        for (i, item) in items.iter().enumerate() {
            if frozen[i] {
                continue;
            }
            let unclamped = if growing {
                if factors > 0.0 {
                    item.base + free * item.grow / factors
                } else {
                    item.base
                }
            } else if scaled > 0.0 {
                item.base + free * item.shrink * item.base.max(0.0) / scaled
            } else {
                item.base
            };
            let size = unclamped.min(item.max).max(item.min).max(0.0);
            clamped[i] = if size > unclamped {
                1
            } else if size < unclamped {
                -1
            } else {
                0
            };
            violation += size - unclamped;
            target[i] = size;
        }
        for i in 0..items.len() {
            if frozen[i] {
                continue;
            }
            frozen[i] = if violation == 0.0 {
                true
            } else if violation > 0.0 {
                clamped[i] > 0
            } else {
                clamped[i] < 0
            };
        }
        if violation.abs() < 1e-3 {
            break;
        }
    }
    target
}
