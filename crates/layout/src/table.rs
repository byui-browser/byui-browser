//! Table layout: the CSS 2.2 table model (§17) with the automatic table
//! layout algorithm (§17.5.2.2) and separated borders (§17.6.1).
//!
//! A table box's children are sorted into captions, row groups, rows, and
//! cells by their [`TableRole`]. Content in the wrong place is wrapped in
//! anonymous boxes as §17.2.1 requires: a cell outside a row gets an
//! anonymous row, a row outside a row group gets an anonymous row group,
//! and anything else gets an anonymous cell. Cells are placed in a grid that
//! honors `colspan` and `rowspan`. Column widths come from the cells'
//! min-content and max-content widths, fixed `width`s, and percentage
//! `width`s; the table's `auto` width shrinks to fit them. Rows are as tall
//! as their tallest cell (or their own `height`), and each cell's content is
//! placed by its `vertical-align`.
//!
//! Limitations: `table-layout: fixed` uses the automatic algorithm,
//! `border-collapse: collapse` only removes the spacing between cells (the
//! borders are not merged), `baseline` cell alignment aligns to the top,
//! `<col>`/`<colgroup>` widths, `visibility: collapse`, and `empty-cells`
//! are ignored, and a table taller than its rows does not stretch them.

use std::borrow::Cow;
use std::rc::Rc;

use crate::block::{BlockResult, ContainingBlock, box_style, placement};
use crate::box_tree::{BlockBox, BlockContents};
use crate::layout::Context;
use crate::positioned::PendingAbsolute;
use crate::style::{BoxSizing, ComputedStyle, Dimension, TableRole, VerticalAlign};
use crate::tree::{BoxKind, LayoutBox};
use crate::{Edges, Rect};

/// A table's boxes sorted into the table grid.
struct Grid<'a> {
    /// Captions above the rows, in document order.
    top_captions: Vec<&'a BlockBox>,
    /// Captions below the rows (`caption-side: bottom`).
    bottom_captions: Vec<&'a BlockBox>,
    /// Row groups in layout order: the first header group, the body groups,
    /// then the first footer group (§17.2).
    groups: Vec<Group<'a>>,
    /// Every row of every group, top to bottom.
    rows: Vec<Row<'a>>,
    /// Every cell, in row-major order of its top-left slot.
    cells: Vec<Cell<'a>>,
    /// The number of columns.
    columns: usize,
    /// Absolutely positioned children; their static position is the table's
    /// content-box origin.
    absolutes: Vec<&'a BlockBox>,
}

/// A row group: a `table-row-group` (or header/footer group) box, or an
/// anonymous group around rows placed directly in the table.
struct Group<'a> {
    block: Cow<'a, BlockBox>,
    /// The group's rows, as a range of [`Grid::rows`].
    rows: std::ops::Range<usize>,
}

/// One table row, owned by a [`Group`].
struct Row<'a> {
    block: Cow<'a, BlockBox>,
}

/// One cell, at its top-left slot in the grid.
struct Cell<'a> {
    block: Cow<'a, BlockBox>,
    row: usize,
    column: usize,
    colspan: usize,
    rowspan: usize,
}

/// The width requirements of one column (§17.5.2.2).
#[derive(Debug, Clone, Copy, Default)]
struct Column {
    /// The widest min-content width of its cells (border box).
    min: f32,
    /// The widest max-content width of its cells (border box).
    max: f32,
    /// The largest percentage `width` of its cells.
    percent: Option<f32>,
    /// The largest fixed `width` of its cells (border box).
    fixed: Option<f32>,
}

/// An anonymous box of `role` inheriting from `parent`, holding `contents`.
fn anonymous(parent: &ComputedStyle, role: TableRole, contents: BlockContents) -> BlockBox {
    let mut style = ComputedStyle::anonymous(Some(parent));
    style.table_role = role;
    BlockBox {
        node: None,
        style: Rc::new(style),
        establishes_bfc: true,
        clips_contents: false,
        centers_lines: false,
        contents,
        control: None,
    }
}

/// The block-level children of a table-internal box, or its inline content
/// wrapped as one block when it has no block-level children.
fn children_of(block: &BlockBox) -> Cow<'_, [BlockBox]> {
    match &block.contents {
        BlockContents::Blocks(list) => Cow::Borrowed(list.as_slice()),
        BlockContents::Inlines(items) if items.is_empty() => Cow::Owned(Vec::new()),
        contents => Cow::Owned(vec![anonymous(
            &block.style,
            TableRole::None,
            contents.clone(),
        )]),
    }
}

/// Whether `block` is a table box (`display: table` or `inline-table`).
pub(crate) fn is_table(block: &BlockBox) -> bool {
    matches!(
        block.style.display,
        crate::style::Display::Box {
            inside: crate::style::DisplayInside::Table,
            ..
        }
    ) && !matches!(block.contents, BlockContents::Replaced(_))
}

impl<'a> Grid<'a> {
    /// Sorts the children of the table box `table` into the grid.
    fn new(table: &'a BlockBox) -> Self {
        let mut grid = Grid {
            top_captions: Vec::new(),
            bottom_captions: Vec::new(),
            groups: Vec::new(),
            rows: Vec::new(),
            cells: Vec::new(),
            columns: 0,
            absolutes: Vec::new(),
        };
        // Row groups in document order, then reordered: header, bodies,
        // footer. Rows and other boxes directly in the table are collected
        // into anonymous groups.
        let mut header = None;
        let mut footer = None;
        let mut bodies: Vec<Cow<'a, BlockBox>> = Vec::new();
        let mut loose: Vec<BlockBox> = Vec::new();
        let list: &'a [BlockBox] = match &table.contents {
            BlockContents::Blocks(list) => list,
            BlockContents::Inlines(items) if !items.is_empty() => {
                // Text directly in a table gets an anonymous cell.
                loose.push(anonymous(
                    &table.style,
                    TableRole::None,
                    table.contents.clone(),
                ));
                &[]
            }
            _ => &[],
        };
        let flush = |loose: &mut Vec<BlockBox>, bodies: &mut Vec<Cow<'a, BlockBox>>| {
            if !loose.is_empty() {
                let rows = std::mem::take(loose);
                bodies.push(Cow::Owned(anonymous(
                    &table.style,
                    TableRole::RowGroup,
                    BlockContents::Blocks(rows),
                )));
            }
        };
        for child in list {
            if child.style.is_absolutely_positioned() {
                grid.absolutes.push(child);
                continue;
            }
            match child.style.table_role {
                TableRole::Caption if child.style.caption_bottom => {
                    grid.bottom_captions.push(child);
                }
                TableRole::Caption => grid.top_captions.push(child),
                TableRole::Column | TableRole::ColumnGroup => {}
                TableRole::HeaderGroup if header.is_none() => {
                    flush(&mut loose, &mut bodies);
                    header = Some(Cow::Borrowed(child));
                }
                TableRole::FooterGroup if footer.is_none() => {
                    flush(&mut loose, &mut bodies);
                    footer = Some(Cow::Borrowed(child));
                }
                role if role.is_row_group() => {
                    flush(&mut loose, &mut bodies);
                    bodies.push(Cow::Borrowed(child));
                }
                _ => loose.push(child.clone()),
            }
        }
        flush(&mut loose, &mut bodies);
        for group in header.into_iter().chain(bodies).chain(footer) {
            grid.add_group(group);
        }
        grid
    }

    /// Adds a row group and its rows and cells.
    fn add_group(&mut self, group: Cow<'a, BlockBox>) {
        let first = self.rows.len();
        // Rows of this group in order; anything that is not a row is
        // wrapped in an anonymous row (consecutive boxes share one).
        let mut rows: Vec<Cow<'a, BlockBox>> = Vec::new();
        let mut loose: Vec<BlockBox> = Vec::new();
        let flush = |loose: &mut Vec<BlockBox>, rows: &mut Vec<Cow<'a, BlockBox>>| {
            if !loose.is_empty() {
                rows.push(Cow::Owned(anonymous(
                    &group.style,
                    TableRole::Row,
                    BlockContents::Blocks(std::mem::take(loose)),
                )));
            }
        };
        let children: Vec<Cow<'a, BlockBox>> = match &group {
            Cow::Borrowed(block) => match children_of(block) {
                Cow::Borrowed(list) => list.iter().map(Cow::Borrowed).collect(),
                Cow::Owned(list) => list.into_iter().map(Cow::Owned).collect(),
            },
            Cow::Owned(block) => children_of(block).iter().cloned().map(Cow::Owned).collect(),
        };
        for child in children {
            if child.style.table_role == TableRole::Row {
                flush(&mut loose, &mut rows);
                rows.push(child);
            } else {
                loose.push(child.into_owned());
            }
        }
        flush(&mut loose, &mut rows);
        let end = first + rows.len();
        // Slots taken by row-spanning cells from earlier rows of this group,
        // as (row, column) pairs.
        let mut occupied: Vec<Vec<bool>> = vec![Vec::new(); rows.len()];
        for (offset, row) in rows.into_iter().enumerate() {
            let row_index = first + offset;
            let cells: Vec<Cow<'a, BlockBox>> = {
                let mut cells = Vec::new();
                let mut loose: Vec<BlockBox> = Vec::new();
                let children: Vec<Cow<'a, BlockBox>> = match &row {
                    Cow::Borrowed(block) => match children_of(block) {
                        Cow::Borrowed(list) => list.iter().map(Cow::Borrowed).collect(),
                        Cow::Owned(list) => list.into_iter().map(Cow::Owned).collect(),
                    },
                    Cow::Owned(block) => {
                        children_of(block).iter().cloned().map(Cow::Owned).collect()
                    }
                };
                for child in children {
                    if child.style.table_role == TableRole::Cell {
                        if !loose.is_empty() {
                            cells.push(Cow::Owned(anonymous(
                                &row.style,
                                TableRole::Cell,
                                BlockContents::Blocks(std::mem::take(&mut loose)),
                            )));
                        }
                        cells.push(child);
                    } else {
                        loose.push(child.into_owned());
                    }
                }
                if !loose.is_empty() {
                    cells.push(Cow::Owned(anonymous(
                        &row.style,
                        TableRole::Cell,
                        BlockContents::Blocks(loose),
                    )));
                }
                cells
            };
            let mut column = 0;
            for cell in cells {
                while occupied[offset].get(column).copied().unwrap_or(false) {
                    column += 1;
                }
                let (colspan, rowspan) = cell.style.table_span;
                let colspan = colspan.max(1) as usize;
                // A row span stops at the end of its row group (§17.2.1 of
                // HTML's table model).
                let rowspan = (rowspan.max(1) as usize).min(end - row_index);
                for slots in occupied.iter_mut().skip(offset).take(rowspan) {
                    if slots.len() < column + colspan {
                        slots.resize(column + colspan, false);
                    }
                    for slot in &mut slots[column..column + colspan] {
                        *slot = true;
                    }
                }
                self.cells.push(Cell {
                    block: cell,
                    row: row_index,
                    column,
                    colspan,
                    rowspan,
                });
                column += colspan;
                self.columns = self.columns.max(column);
            }
            self.rows.push(Row { block: row });
        }
        self.groups.push(Group {
            block: group,
            rows: first..end,
        });
    }
}

/// The horizontal and vertical spacing between cells of `style`'s table.
fn spacing(style: &ComputedStyle) -> (f32, f32) {
    if style.border_collapse {
        (0.0, 0.0)
    } else {
        style.border_spacing
    }
}

/// The total horizontal spacing of `columns` columns: one gap before each
/// column and one after the last.
fn horizontal_spacing(columns: usize, spacing: f32) -> f32 {
    if columns == 0 {
        0.0
    } else {
        spacing * (columns + 1) as f32
    }
}

/// The larger of two optional sizes; `None` when both are.
fn larger(a: Option<f32>, b: Option<f32>) -> Option<f32> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

/// Adds `extra` to `columns[range]`, in proportion to `weight` of each (or
/// equally when the weights are all zero).
fn distribute(
    columns: &mut [f32],
    range: std::ops::Range<usize>,
    extra: f32,
    weight: impl Fn(usize) -> f32,
) {
    let total: f32 = range.clone().map(&weight).sum();
    let count = range.len() as f32;
    for index in range {
        let share = if total > 0.0 {
            weight(index) / total
        } else {
            1.0 / count
        };
        columns[index] += extra * share;
    }
}

impl Context<'_> {
    /// The width requirements of each column of `grid`.
    fn column_requirements(&self, grid: &Grid<'_>, h_spacing: f32) -> Vec<Column> {
        let mut columns = vec![Column::default(); grid.columns];
        let mut order: Vec<&Cell<'_>> = grid.cells.iter().collect();
        // Single-column cells first, then wider spans over their result.
        order.sort_by_key(|cell| cell.colspan);
        for cell in order {
            let style = &cell.block.style;
            let (min_content, max_content) = self.intrinsic_content_sizes(&cell.block);
            let fixed = |value: Dimension| match value {
                Dimension::Px(px) => px,
                _ => 0.0,
            };
            let edges = style.borders.border_width.horizontal()
                + fixed(style.padding.left)
                + fixed(style.padding.right);
            let mut min = min_content + edges;
            let mut max = max_content.max(min_content) + edges;
            let mut percent = None;
            let mut fixed_width = None;
            match style.width {
                Dimension::Px(_) => {
                    let width = style.content_width(None).unwrap_or(0.0) + edges;
                    max = width.max(min);
                    fixed_width = Some(max);
                }
                Dimension::Percent(value) => percent = Some(value),
                _ => {}
            }
            if style.nowrap {
                min = max;
            }
            let span = cell.column..cell.column + cell.colspan;
            if cell.colspan == 1 {
                let column = &mut columns[cell.column];
                column.min = column.min.max(min);
                column.max = column.max.max(max);
                column.percent = larger(column.percent, percent);
                column.fixed = larger(column.fixed, fixed_width);
                continue;
            }
            // A spanning cell widens its columns only by what they lack.
            let gaps = h_spacing * (cell.colspan - 1) as f32;
            let mut mins: Vec<f32> = columns.iter().map(|column| column.min).collect();
            let mut maxes: Vec<f32> = columns.iter().map(|column| column.max).collect();
            let spanned_min: f32 = mins[span.clone()].iter().sum::<f32>() + gaps;
            if min > spanned_min {
                let weights = maxes.clone();
                distribute(&mut mins, span.clone(), min - spanned_min, |i| weights[i]);
            }
            let spanned_max: f32 = maxes[span.clone()].iter().sum::<f32>() + gaps;
            if max > spanned_max {
                let weights = maxes.clone();
                distribute(&mut maxes, span.clone(), max - spanned_max, |i| weights[i]);
            }
            for index in span {
                columns[index].min = mins[index];
                columns[index].max = maxes[index].max(mins[index]);
            }
        }
        columns
    }

    /// The min-content and max-content widths of a table's content box: its
    /// columns and spacing, and its captions (§17.5.2.2 step 2).
    pub(crate) fn table_intrinsic_sizes(&self, table: &BlockBox) -> (f32, f32) {
        let grid = Grid::new(table);
        let (h_spacing, _) = spacing(&table.style);
        let columns = self.column_requirements(&grid, h_spacing);
        let spacing = horizontal_spacing(columns.len(), h_spacing);
        let min = columns.iter().map(|column| column.min).sum::<f32>() + spacing;
        // Percentage columns widen the table until each gets its share
        // next to the other columns' max-content widths.
        let mut remaining_percent = 100.0_f32;
        let mut percent_width = 0.0_f32;
        let mut other_max = 0.0_f32;
        for column in &columns {
            match column.percent {
                Some(percent) if percent > 0.0 => {
                    let percent = percent.min(remaining_percent);
                    if percent > 0.0 {
                        percent_width = percent_width.max(column.max * 100.0 / percent);
                    }
                    remaining_percent -= percent;
                }
                _ => other_max += column.max,
            }
        }
        let max_sum = columns.iter().map(|column| column.max).sum::<f32>();
        let other_width = if remaining_percent > 0.0 {
            other_max * 100.0 / remaining_percent
        } else if other_max > 0.0 {
            // The percentages take everything, yet other columns need room:
            // keep them at their max-content widths.
            max_sum
        } else {
            0.0
        };
        let max = max_sum.max(percent_width).max(other_width) + spacing;
        let captions = grid
            .top_captions
            .iter()
            .chain(&grid.bottom_captions)
            .map(|caption| self.intrinsic_outer_sizes(caption).0)
            .fold(0.0_f32, f32::max);
        (min.max(captions), max.max(min).max(captions))
    }

    /// The used content-box width of a table in normal flow (§17.5.2.2): a
    /// specified `width`, or else the max-content width limited to
    /// `available`, but never narrower than the min-content width.
    pub(crate) fn table_used_width(
        &self,
        table: &BlockBox,
        specified: Option<f32>,
        available: f32,
    ) -> f32 {
        let (min, max) = self.table_intrinsic_sizes(table);
        match specified {
            Some(width) => width.max(min),
            None => max.min(available).max(min),
        }
    }

    /// The used widths (border boxes) of `columns` sharing `width`, the
    /// table's content width less its spacing.
    fn column_widths(columns: &[Column], width: f32) -> Vec<f32> {
        let mut widths: Vec<f32> = columns.iter().map(|column| column.min).collect();
        let mut remaining = width - widths.iter().sum::<f32>();
        if remaining <= 0.0 || columns.is_empty() {
            return widths;
        }
        let is_percent = |column: &Column| column.percent.is_some_and(|percent| percent > 0.0);
        let is_fixed = |column: &Column| !is_percent(column) && column.fixed.is_some();
        let is_auto = |column: &Column| !is_percent(column) && column.fixed.is_none();
        // Grow each kind of column toward its target in priority order:
        // percentages, then fixed widths, then max-content widths.
        let target = |stage: usize, column: &Column| match stage {
            0 => is_percent(column).then(|| column.percent.unwrap_or(0.0) / 100.0 * width),
            1 => is_fixed(column).then(|| column.fixed.unwrap_or(0.0)),
            _ => is_auto(column).then_some(column.max),
        };
        for stage in 0..3 {
            let wants: Vec<f32> = columns
                .iter()
                .zip(&widths)
                .map(|(column, used)| {
                    target(stage, column).map_or(0.0, |want| (want - used).max(0.0))
                })
                .collect();
            let total: f32 = wants.iter().sum();
            if total <= 0.0 {
                continue;
            }
            let fraction = (remaining / total).min(1.0);
            for (used, want) in widths.iter_mut().zip(&wants) {
                *used += want * fraction;
            }
            remaining -= total * fraction;
            if remaining <= 0.0 {
                return widths;
            }
        }
        // Space left over goes to auto columns by their max-content widths,
        // or else to fixed columns, or else to percentage columns.
        let all = 0..columns.len();
        if columns.iter().any(is_auto) {
            distribute(&mut widths, all, remaining, |i| {
                if is_auto(&columns[i]) {
                    columns[i].max.max(f32::MIN_POSITIVE)
                } else {
                    0.0
                }
            });
        } else if columns.iter().any(is_fixed) {
            let used = widths.clone();
            distribute(&mut widths, all, remaining, |i| {
                if is_fixed(&columns[i]) {
                    used[i].max(f32::MIN_POSITIVE)
                } else {
                    0.0
                }
            });
        } else {
            distribute(&mut widths, all, remaining, |i| {
                columns[i].percent.unwrap_or(0.0)
            });
        }
        widths
    }

    /// Lays out a cell (or caption) at a used border-box `width`, which is
    /// also the basis its percentage padding resolves against.
    fn layout_at_width(&self, block: &BlockBox, width: f32, cb: ContainingBlock) -> BlockResult {
        let mut sized = block.clone();
        let mut style = (*block.style).clone();
        let edges = style.outer_edges(Some(width)).horizontal();
        style.box_sizing = BoxSizing::ContentBox;
        style.width = Dimension::Px((width - edges).max(0.0));
        style.min_width = Dimension::Px(0.0);
        style.max_width = Dimension::Auto;
        if style.table_role == TableRole::Cell {
            // Table cells have no margins (§17.5).
            style.margin = crate::Sides::from_array([Dimension::Px(0.0); 4]);
        }
        sized.style = Rc::new(style);
        self.layout_block_level(&sized, ContainingBlock::new(width, cb.height), None)
    }

    /// Lays out the rows and captions of the table box `table` whose used
    /// content width is `width`, pushing their fragments (relative to the
    /// content-box origin) to `children`. Returns the content height and the
    /// absolutely positioned descendants the table does not contain.
    pub(crate) fn layout_table(
        &self,
        table: &BlockBox,
        width: f32,
        children: &mut Vec<LayoutBox>,
    ) -> (f32, bool, Vec<PendingAbsolute>) {
        let grid = Grid::new(table);
        let (h_spacing, v_spacing) = spacing(&table.style);
        let columns = self.column_requirements(&grid, h_spacing);
        let column_space = (width - horizontal_spacing(columns.len(), h_spacing)).max(0.0);
        let widths = Self::column_widths(&columns, column_space);
        // The left edge of each column.
        let mut lefts = Vec::with_capacity(widths.len());
        let mut x = h_spacing;
        for used in &widths {
            lefts.push(x);
            x += used + h_spacing;
        }
        let cb = ContainingBlock::new(width, None);
        let mut absolutes: Vec<PendingAbsolute> = grid
            .absolutes
            .iter()
            .map(|block| PendingAbsolute {
                block: (*block).clone(),
                x: 0.0,
                y: 0.0,
            })
            .collect();

        // Captions above the grid.
        let mut y = 0.0_f32;
        let place_caption = |caption: &BlockBox,
                             y: &mut f32,
                             children: &mut Vec<LayoutBox>,
                             absolutes: &mut Vec<PendingAbsolute>| {
            let result = self.layout_at_width(caption, width, cb);
            let margin = result.fragment.margin;
            let height = result.fragment.rect.height;
            let (fragment, nested) = result.place(margin.left, *y + margin.top);
            *y += margin.top + height + margin.bottom;
            children.push(fragment);
            absolutes.extend(nested);
        };
        for caption in &grid.top_captions {
            place_caption(caption, &mut y, children, &mut absolutes);
        }

        // Lay out each cell at its spanned width, then size the rows.
        let cell_width = |cell: &Cell<'_>| {
            widths[cell.column..cell.column + cell.colspan]
                .iter()
                .sum::<f32>()
                + h_spacing * (cell.colspan - 1) as f32
        };
        let laid_out: Vec<BlockResult> = grid
            .cells
            .iter()
            .map(|cell| self.layout_at_width(&cell.block, cell_width(cell), cb))
            .collect();
        let mut heights: Vec<f32> = grid
            .rows
            .iter()
            .map(|row| {
                row.block
                    .style
                    .content_height(Some(width), None)
                    .unwrap_or(0.0)
            })
            .collect();
        for (cell, result) in grid.cells.iter().zip(&laid_out) {
            if cell.rowspan == 1 {
                heights[cell.row] = heights[cell.row].max(result.fragment.rect.height);
            }
        }
        for (cell, result) in grid.cells.iter().zip(&laid_out) {
            if cell.rowspan > 1 {
                let rows = cell.row..cell.row + cell.rowspan;
                let spanned = heights[rows.clone()].iter().sum::<f32>()
                    + v_spacing * (cell.rowspan - 1) as f32;
                let lacking = result.fragment.rect.height - spanned;
                if lacking > 0.0 {
                    heights[rows.end - 1] += lacking;
                }
            }
        }
        let mut tops = Vec::with_capacity(heights.len());
        let rows_top = y;
        if !grid.rows.is_empty() {
            y += v_spacing;
        }
        for height in &heights {
            tops.push(y);
            y += height + v_spacing;
        }

        // Place the cells, grouped under their rows and row groups.
        let row_width = (width - 2.0 * h_spacing).max(0.0);
        let mut row_cells: Vec<Vec<LayoutBox>> = vec![Vec::new(); grid.rows.len()];
        for (cell, result) in grid.cells.iter().zip(laid_out) {
            let rows = cell.row..cell.row + cell.rowspan;
            let height =
                heights[rows.clone()].iter().sum::<f32>() + v_spacing * (cell.rowspan - 1) as f32;
            let free = (height - result.fragment.rect.height).max(0.0);
            let shift = match cell.block.style.vertical_align {
                VerticalAlign::Middle => free / 2.0,
                VerticalAlign::Bottom => free,
                VerticalAlign::Top
                | VerticalAlign::Baseline
                | VerticalAlign::TextTop
                | VerticalAlign::TextBottom => 0.0,
            };
            let mut result = result;
            for child in &mut result.fragment.children {
                child.translate(0.0, shift);
            }
            for line in &mut result.fragment.lines {
                line.translate(0.0, shift);
            }
            for absolute in &mut result.absolutes {
                absolute.translate(0.0, shift);
            }
            result.fragment.rect.height = height;
            let (fragment, nested) = result.place(lefts[cell.column], tops[cell.row]);
            row_cells[cell.row].push(fragment);
            absolutes.extend(nested);
        }
        let mut row_cells = row_cells.into_iter();
        for group in &grid.groups {
            let mut rows = Vec::new();
            for index in group.rows.clone() {
                let cells = row_cells.next().unwrap_or_default();
                rows.push(internal_box(
                    &grid.rows[index].block,
                    Rect {
                        x: h_spacing,
                        y: tops[index],
                        width: row_width,
                        height: heights[index],
                    },
                    cells,
                ));
            }
            let (top, bottom) = match (group.rows.clone().next(), group.rows.clone().last()) {
                (Some(first), Some(last)) => (tops[first], tops[last] + heights[last]),
                _ => continue,
            };
            children.push(internal_box(
                &group.block,
                Rect {
                    x: h_spacing,
                    y: top,
                    width: row_width,
                    height: bottom - top,
                },
                rows,
            ));
        }
        log::trace!(
            "table node {:?}: {} rows x {} columns, rows {rows_top}..{y}",
            table.node,
            grid.rows.len(),
            grid.columns
        );

        for caption in &grid.bottom_captions {
            place_caption(caption, &mut y, children, &mut absolutes);
        }
        let has_content = !grid.rows.is_empty()
            || !grid.top_captions.is_empty()
            || !grid.bottom_captions.is_empty();
        (y, has_content, absolutes)
    }
}

/// The fragment of a row or row group: its own background and borders
/// spanning `rect`, holding `children`.
fn internal_box(block: &BlockBox, rect: Rect, children: Vec<LayoutBox>) -> LayoutBox {
    LayoutBox {
        kind: if block.node.is_some() {
            BoxKind::Block
        } else {
            BoxKind::AnonymousBlock
        },
        node: block.node,
        rect,
        margin: Edges::default(),
        padding: Edges::default(),
        style: box_style(&block.style),
        placement: placement(&block.style),
        children,
        lines: Vec::new(),
        select_arrow: false,
        image: None,
        control: None,
        embed: None,
    }
}
