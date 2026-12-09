//! Grid formatting contexts (CSS Grid Layout 1).
//!
//! A grid container's in-flow children become grid items. Layout follows
//! the specification's grid sizing algorithm:
//!
//! 1. The explicit grid comes from `grid-template-rows`,
//!    `grid-template-columns`, and `grid-template-areas`, with `repeat()`
//!    expanded (`auto-fill` and `auto-fit` against the container's definite
//!    or maximum size, §7.2.3.2) and line names collected, including the
//!    implicit `<area>-start` / `<area>-end` names of named areas (§7.3.2).
//! 2. Items are placed (§8.5): definite positions first, then items locked
//!    to a row (or column) and finally auto-placed items, in sparse or
//!    `dense` order, along `grid-auto-flow`'s axis. Implicit tracks take
//!    their sizes from `grid-auto-rows` / `grid-auto-columns`.
//! 3. Columns, then rows, go through the track sizing algorithm (§11):
//!    fixed, intrinsic (`auto`, `min-content`, `max-content`,
//!    `fit-content()`), and flexible (`fr`) sizing functions, including items
//!    spanning several tracks and the automatic minimum size of items (§6.6).
//!    Remaining space is distributed by `justify-content` / `align-content`;
//!    `normal` and `stretch` grow `auto` tracks.
//! 4. Items are laid out in their grid areas and aligned with
//!    `justify-self` / `align-self` (defaulting to `justify-items` /
//!    `align-items`); `normal` stretches non-replaced items with an `auto`
//!    size, and `auto` margins absorb free space.
//!
//! Items are emitted in order-modified document order, so overlapping items
//! paint in that order (each one atomically, see
//! [`crate::BoxStyle::paints_atomically`]) and `z-index` applies to them
//! without positioning. Absolutely positioned children of a positioned grid
//! container use their grid area, from their placement properties, as the
//! containing block (§9.1); `auto` lines mean the padding edges.
//!
//! The container's own min-content and max-content widths are the sums of
//! its columns sized under those constraints, so grids work inside flex
//! items, inline-blocks, and floats.
//!
//! Limitations: baseline alignment (`baseline` values of `align-*` and
//! `justify-*`) falls back to `start`; `subgrid` and `masonry` are not
//! supported (the declarations are rejected at parse time); writing modes
//! and right-to-left directions are not considered, so `left`/`start` are
//! the same edge; percentages in `grid-template-rows` against an indefinite
//! height and in columns while measuring intrinsic sizes behave as `auto`;
//! and the first and last baselines of a grid container are not exported to
//! its parent.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use css::grid::{AutoFlow, GridAreas, GridLine, RepeatCount, TrackBreadth, TrackListItem};
use css::values::LengthContext;

use crate::block::{BlockResult, CollapsibleMargin, ContainingBlock, FlowResult};
use crate::box_tree::{BlockBox, BlockContents};
use crate::layout::Context;
use crate::positioned::PendingAbsolute;
use crate::style::{BoxSizing, ComputedStyle, Dimension, Position};
use crate::tree::{LayoutBox, Placement};
use crate::{Edges, Rect};

/// One sizing function of a track with lengths resolved to CSS pixels
/// (percentages are kept until the container size is known).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Breadth {
    /// A length or percentage.
    Fixed(Dimension),
    /// `<flex>` (`fr`), as a maximum only.
    Flex(f32),
    MinContent,
    MaxContent,
    Auto,
}

/// A track's minimum and maximum sizing functions (CSS Grid 1 §7.2.1).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct TrackSizing {
    pub min: Breadth,
    pub max: Breadth,
    /// The `fit-content()` argument; `max` is then `max-content`.
    pub fit_content: Option<Dimension>,
}

impl TrackSizing {
    /// `auto`: the initial implicit track size.
    pub(crate) const AUTO: Self = Self {
        min: Breadth::Auto,
        max: Breadth::Auto,
        fit_content: None,
    };

    fn from_css(size: &css::grid::TrackSize, context: &LengthContext) -> Self {
        let breadth = |breadth: &TrackBreadth| match breadth {
            TrackBreadth::Fixed(length) => {
                length_percentage(length, context).map_or(Breadth::Auto, Breadth::Fixed)
            }
            TrackBreadth::Flex(flex) => Breadth::Flex(*flex),
            TrackBreadth::MinContent => Breadth::MinContent,
            TrackBreadth::MaxContent => Breadth::MaxContent,
            TrackBreadth::Auto => Breadth::Auto,
        };
        match size {
            css::grid::TrackSize::Breadth(TrackBreadth::Flex(flex)) => Self {
                min: Breadth::Auto,
                max: Breadth::Flex(*flex),
                fit_content: None,
            },
            css::grid::TrackSize::Breadth(value) => {
                let value = breadth(value);
                Self {
                    min: value,
                    max: value,
                    fit_content: None,
                }
            }
            css::grid::TrackSize::MinMax(min, max) => Self {
                min: breadth(min),
                max: breadth(max),
                fit_content: None,
            },
            css::grid::TrackSize::FitContent(limit) => Self {
                min: Breadth::Auto,
                max: Breadth::MaxContent,
                fit_content: length_percentage(limit, context),
            },
        }
    }
}

/// A component of `grid-template-rows` / `grid-template-columns` with
/// lengths resolved.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum TemplateItem {
    Names(Vec<String>),
    Track(TrackSizing),
    Repeat(RepeatCount, Vec<TemplateItem>),
}

/// The grid properties of one element: container properties (templates,
/// implicit tracks, flow, gaps, alignment defaults) and item properties
/// (placement and self-alignment).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct GridStyle {
    /// `grid-template-rows`; empty for `none`.
    pub rows: Vec<TemplateItem>,
    /// `grid-template-columns`; empty for `none`.
    pub columns: Vec<TemplateItem>,
    /// `grid-template-areas`; `None` for `none`.
    pub areas: Option<GridAreas>,
    /// `grid-auto-rows`, never empty.
    pub auto_rows: Vec<TrackSizing>,
    /// `grid-auto-columns`, never empty.
    pub auto_columns: Vec<TrackSizing>,
    /// `grid-auto-flow`.
    pub auto_flow: AutoFlow,
    pub row_start: GridLine,
    pub row_end: GridLine,
    pub column_start: GridLine,
    pub column_end: GridLine,
    /// `row-gap`, a length or a percentage of the content box height.
    pub row_gap: Dimension,
    /// `column-gap`, a length or a percentage of the content box width.
    pub column_gap: Dimension,
    /// `justify-items`, lowercased; `normal` initially.
    pub justify_items: String,
    /// `justify-self`, lowercased; `auto` initially.
    pub justify_self: String,
    /// `align-items`, lowercased; `normal` initially.
    pub align_items: String,
    /// `align-self`, lowercased; `auto` initially.
    pub align_self: String,
    /// `justify-content`, lowercased; `normal` initially.
    pub justify_content: String,
    /// `align-content`, lowercased; `normal` initially.
    pub align_content: String,
}

impl Default for GridStyle {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            columns: Vec::new(),
            areas: None,
            auto_rows: vec![TrackSizing::AUTO],
            auto_columns: vec![TrackSizing::AUTO],
            auto_flow: AutoFlow::default(),
            row_start: GridLine::Auto,
            row_end: GridLine::Auto,
            column_start: GridLine::Auto,
            column_end: GridLine::Auto,
            row_gap: Dimension::Px(0.0),
            column_gap: Dimension::Px(0.0),
            justify_items: "normal".to_owned(),
            justify_self: "auto".to_owned(),
            align_items: "normal".to_owned(),
            align_self: "auto".to_owned(),
            justify_content: "normal".to_owned(),
            align_content: "normal".to_owned(),
        }
    }
}

thread_local! {
    /// The shared style of elements that set no grid property.
    static DEFAULT_GRID: Rc<GridStyle> = Rc::new(GridStyle::default());
}

/// Converts a parsed `<length-percentage>` to a [`Dimension`].
fn length_percentage(
    value: &css::grid::LengthPercentage,
    context: &LengthContext,
) -> Option<Dimension> {
    match value {
        css::grid::LengthPercentage::Length(length) => Some(Dimension::Px(length.to_px(context))),
        css::grid::LengthPercentage::Percent(percent) => Some(Dimension::Percent(*percent)),
        css::grid::LengthPercentage::Calc(text) => {
            let expr = css::values::parse_calc_expression(text, context)?;
            Some(match expr.as_linear() {
                Some((px, 0.0)) => Dimension::Px(px),
                Some((px, percent)) => Dimension::Calc { px, percent },
                None if expr.has_percent() => Dimension::Expr(crate::style::intern_calc(expr)),
                None => Dimension::Px(expr.resolve(0.0)),
            })
        }
    }
}

fn template(list: &css::grid::TrackList, context: &LengthContext) -> Vec<TemplateItem> {
    fn convert(items: &[TrackListItem], context: &LengthContext) -> Vec<TemplateItem> {
        items
            .iter()
            .map(|item| match item {
                TrackListItem::Names(names) => TemplateItem::Names(names.clone()),
                TrackListItem::Size(size) => {
                    TemplateItem::Track(TrackSizing::from_css(size, context))
                }
                TrackListItem::Repeat(count, inner) => {
                    TemplateItem::Repeat(*count, convert(inner, context))
                }
            })
            .collect()
    }
    convert(&list.items, context)
}

/// Normalizes an alignment value: lowercase, single spaces.
fn keyword(value: &str) -> String {
    value
        .split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

/// The box alignment keywords layout accepts in alignment values.
const ALIGNMENT_KEYWORDS: [&str; 22] = [
    "normal",
    "stretch",
    "center",
    "start",
    "end",
    "flex-start",
    "flex-end",
    "self-start",
    "self-end",
    "left",
    "right",
    "baseline",
    "first",
    "last",
    "safe",
    "unsafe",
    "space-between",
    "space-around",
    "space-evenly",
    "auto",
    "legacy",
    "anchor-center",
];

impl GridStyle {
    /// The initial grid properties, shared between elements.
    pub(crate) fn shared_default() -> Rc<GridStyle> {
        DEFAULT_GRID.with(Rc::clone)
    }

    /// Reads the grid properties from an element's declarations; `get`
    /// returns a property's computed text. Invalid or CSS-wide values keep
    /// the initial value.
    pub(crate) fn from_declarations<'a>(
        get: impl Fn(&str) -> Option<&'a str>,
        context: &LengthContext,
    ) -> Rc<GridStyle> {
        const PROPERTIES: [&str; 18] = [
            "grid-template-rows",
            "grid-template-columns",
            "grid-template-areas",
            "grid-auto-rows",
            "grid-auto-columns",
            "grid-auto-flow",
            "grid-row-start",
            "grid-row-end",
            "grid-column-start",
            "grid-column-end",
            "row-gap",
            "column-gap",
            "justify-items",
            "justify-self",
            "align-items",
            "align-self",
            "justify-content",
            "align-content",
        ];
        if PROPERTIES.iter().all(|property| get(property).is_none()) {
            return DEFAULT_GRID.with(Rc::clone);
        }
        let mut style = GridStyle::default();
        if let Some(list) = get("grid-template-rows").and_then(css::grid::parse_track_list) {
            style.rows = template(&list, context);
        }
        if let Some(list) = get("grid-template-columns").and_then(css::grid::parse_track_list) {
            style.columns = template(&list, context);
        }
        if let Some(areas) = get("grid-template-areas").and_then(css::grid::parse_grid_areas) {
            style.areas = areas;
        }
        let sizes = |property: &str| {
            get(property)
                .and_then(css::grid::parse_track_sizes)
                .map(|sizes| {
                    sizes
                        .iter()
                        .map(|size| TrackSizing::from_css(size, context))
                        .collect::<Vec<_>>()
                })
        };
        if let Some(sizes) = sizes("grid-auto-rows") {
            style.auto_rows = sizes;
        }
        if let Some(sizes) = sizes("grid-auto-columns") {
            style.auto_columns = sizes;
        }
        if let Some(flow) = get("grid-auto-flow").and_then(css::grid::parse_auto_flow) {
            style.auto_flow = flow;
        }
        let line = |property: &str| {
            get(property)
                .and_then(css::grid::parse_grid_line)
                .unwrap_or(GridLine::Auto)
        };
        style.row_start = line("grid-row-start");
        style.row_end = line("grid-row-end");
        style.column_start = line("grid-column-start");
        style.column_end = line("grid-column-end");
        let gap = |property: &str| {
            get(property)
                .and_then(css::grid::parse_length_percentage)
                .and_then(|value| length_percentage(&value, context))
                .unwrap_or(Dimension::Px(0.0))
        };
        style.row_gap = gap("row-gap");
        style.column_gap = gap("column-gap");
        let alignment = |property: &str, target: &mut String| {
            if let Some(value) = get(property)
                && keyword(value)
                    .split(' ')
                    .all(|word| ALIGNMENT_KEYWORDS.contains(&word))
            {
                *target = keyword(value);
            }
        };
        alignment("justify-items", &mut style.justify_items);
        alignment("justify-self", &mut style.justify_self);
        alignment("align-items", &mut style.align_items);
        alignment("align-self", &mut style.align_self);
        alignment("justify-content", &mut style.justify_content);
        alignment("align-content", &mut style.align_content);
        Rc::new(style)
    }
}

/// Whether `style` establishes a grid formatting context.
pub(crate) fn is_grid(style: &ComputedStyle) -> bool {
    matches!(
        style.display,
        crate::style::Display::Box {
            inside: crate::style::DisplayInside::Grid,
            ..
        }
    )
}

// ---------------------------------------------------------------------------
// The explicit grid.

/// One axis of the explicit grid after `repeat()` expansion.
#[derive(Debug, Clone, Default)]
struct ExplicitAxis {
    tracks: Vec<TrackSizing>,
    /// Names of each line, `tracks.len() + 1` entries (more when areas
    /// extend the grid).
    names: Vec<Vec<String>>,
    /// The tracks an `auto-fit` repetition generated.
    auto_fit: Option<std::ops::Range<usize>>,
    /// The number of explicit tracks: the template's, or more when
    /// `grid-template-areas` has more rows or columns.
    count: usize,
}

/// The size a track contributes when counting automatic repetitions: its
/// fixed maximum, else its fixed minimum (§7.2.3.2).
fn repeat_size(track: &TrackSizing, basis: Option<f32>) -> Option<f32> {
    let fixed = |breadth: Breadth| match breadth {
        Breadth::Fixed(dimension) => dimension.resolve(basis),
        _ => None,
    };
    fixed(track.max).or_else(|| fixed(track.min))
}

/// Expands a template with `repeat()`. `available` is the container's
/// definite (or maximum) content size in the axis and `minimum` its
/// definite minimum, which decide the number of automatic repetitions.
fn expand_template(
    items: &[TemplateItem],
    available: Option<f32>,
    minimum: Option<f32>,
    gap: f32,
) -> ExplicitAxis {
    let basis = available.or(minimum);
    // Count the automatic repetitions first.
    let mut fixed_sum = 0.0;
    let mut fixed_tracks = 0usize;
    let mut repeat_sum = 0.0;
    let mut repeat_tracks = 0usize;
    for item in items {
        match item {
            TemplateItem::Track(track) => {
                fixed_sum += repeat_size(track, basis).unwrap_or(0.0);
                fixed_tracks += 1;
            }
            TemplateItem::Repeat(RepeatCount::Count(count), inner) => {
                for track in inner.iter().filter_map(|item| match item {
                    TemplateItem::Track(track) => Some(track),
                    _ => None,
                }) {
                    fixed_sum += *count as f32 * repeat_size(track, basis).unwrap_or(0.0);
                    fixed_tracks += *count as usize;
                }
            }
            TemplateItem::Repeat(_, inner) => {
                for track in inner.iter().filter_map(|item| match item {
                    TemplateItem::Track(track) => Some(track),
                    _ => None,
                }) {
                    repeat_sum += repeat_size(track, basis).unwrap_or(0.0);
                    repeat_tracks += 1;
                }
            }
            TemplateItem::Names(_) => {}
        }
    }
    let total = |repetitions: usize| {
        let tracks = fixed_tracks + repetitions * repeat_tracks;
        fixed_sum + repetitions as f32 * repeat_sum + gap * tracks.saturating_sub(1) as f32
    };
    let step = repeat_sum + gap * repeat_tracks as f32;
    let repetitions = if repeat_tracks == 0 || step <= 0.0 {
        1
    } else if let Some(available) = available {
        let mut repetitions = 1;
        while repetitions < 10_000 && total(repetitions + 1) <= available + 0.01 {
            repetitions += 1;
        }
        repetitions
    } else if let Some(minimum) = minimum {
        let mut repetitions = 1;
        while repetitions < 10_000 && total(repetitions) < minimum - 0.01 {
            repetitions += 1;
        }
        repetitions
    } else {
        1
    };
    let mut axis = ExplicitAxis {
        names: vec![Vec::new()],
        ..ExplicitAxis::default()
    };
    fn push(axis: &mut ExplicitAxis, items: &[TemplateItem]) {
        for item in items {
            match item {
                TemplateItem::Names(names) => axis
                    .names
                    .last_mut()
                    .expect("there is always a current line")
                    .extend(names.iter().cloned()),
                TemplateItem::Track(track) => {
                    axis.tracks.push(*track);
                    axis.names.push(Vec::new());
                }
                TemplateItem::Repeat(..) => {}
            }
        }
    }
    for item in items {
        match item {
            TemplateItem::Repeat(count, inner) => {
                let times = match count {
                    RepeatCount::Count(count) => *count as usize,
                    _ => repetitions,
                };
                let start = axis.tracks.len();
                for _ in 0..times {
                    push(&mut axis, inner);
                }
                if *count == RepeatCount::AutoFit {
                    axis.auto_fit = Some(start..axis.tracks.len());
                }
            }
            other => push(&mut axis, std::slice::from_ref(other)),
        }
    }
    axis.count = axis.tracks.len();
    axis
}

/// Line lookup for one axis of the grid, in explicit line indices: 0 is the
/// first explicit line and `explicit` the last; implicit lines lie outside.
struct Lines {
    explicit: i32,
    names: HashMap<String, Vec<i32>>,
}

impl Lines {
    fn new(axis: &ExplicitAxis, areas: Option<&GridAreas>, rows: bool) -> Self {
        let mut names: HashMap<String, Vec<i32>> = HashMap::new();
        for (index, line) in axis.names.iter().enumerate() {
            for name in line {
                names.entry(name.clone()).or_default().push(index as i32);
            }
        }
        for area in areas
            .map(|areas| areas.areas.as_slice())
            .unwrap_or_default()
        {
            let (start, end) = if rows {
                (area.row_start, area.row_end)
            } else {
                (area.column_start, area.column_end)
            };
            names
                .entry(format!("{}-start", area.name))
                .or_default()
                .push(start as i32);
            names
                .entry(format!("{}-end", area.name))
                .or_default()
                .push(end as i32);
        }
        for lines in names.values_mut() {
            lines.sort_unstable();
            lines.dedup();
        }
        Self {
            explicit: axis.count as i32,
            names,
        }
    }

    /// The line for `<integer> <custom-ident>?` (§8.3).
    fn numbered(&self, index: i32, name: Option<&str>) -> i32 {
        let Some(name) = name else {
            return if index > 0 {
                index - 1
            } else {
                self.explicit + 1 + index
            };
        };
        let lines = self.names.get(name).map(Vec::as_slice).unwrap_or_default();
        let count = lines.len() as i32;
        if index > 0 {
            if index <= count {
                lines[index as usize - 1]
            } else {
                // Implicit lines after the explicit grid all have the name.
                self.explicit + (index - count)
            }
        } else if -index <= count {
            lines[(count + index) as usize]
        } else {
            -(-index - count)
        }
    }

    /// A definite line for a non-span placement value, or `None` for
    /// `auto` and spans.
    fn definite(&self, line: &GridLine, start: bool) -> Option<i32> {
        match line {
            GridLine::Auto | GridLine::Span { .. } => None,
            GridLine::Line { index, name } => Some(self.numbered(*index, name.as_deref())),
            GridLine::Ident(name) => {
                let edge = format!("{name}-{}", if start { "start" } else { "end" });
                Some(
                    match self.names.get(&edge).and_then(|lines| lines.first()) {
                        Some(line) => *line,
                        None => self.numbered(1, Some(name)),
                    },
                )
            }
        }
    }

    /// The far end of a span of `count` lines named `name` (or plain
    /// tracks) from `from`, searching forward or backward.
    fn span_from(&self, from: i32, count: u32, name: Option<&str>, forward: bool) -> i32 {
        let count = count as i32;
        let Some(name) = name else {
            return if forward { from + count } else { from - count };
        };
        let lines = self.names.get(name).map(Vec::as_slice).unwrap_or_default();
        if forward {
            let after: Vec<i32> = lines.iter().copied().filter(|line| *line > from).collect();
            match after.get(count as usize - 1) {
                Some(line) => *line,
                None => from.max(self.explicit) + (count - after.len() as i32),
            }
        } else {
            let before: Vec<i32> = lines
                .iter()
                .rev()
                .copied()
                .filter(|line| *line < from)
                .collect();
            match before.get(count as usize - 1) {
                Some(line) => *line,
                None => from.min(0) - (count - before.len() as i32),
            }
        }
    }

    /// Resolves an item's placement in this axis (§8.3.1): a definite
    /// line range, or `Err(span)` for automatic placement.
    fn resolve(&self, start: &GridLine, end: &GridLine) -> Result<(i32, i32), u32> {
        let start_line = self.definite(start, true);
        let end_line = self.definite(end, false);
        match (start_line, end_line) {
            (Some(a), Some(b)) => Ok(match a.cmp(&b) {
                std::cmp::Ordering::Less => (a, b),
                std::cmp::Ordering::Greater => (b, a),
                std::cmp::Ordering::Equal => (a, a + 1),
            }),
            (Some(a), None) => Ok(match end {
                GridLine::Span { count, name } => {
                    (a, self.span_from(a, *count, name.as_deref(), true))
                }
                _ => (a, a + 1),
            }),
            (None, Some(b)) => Ok(match start {
                GridLine::Span { count, name } => {
                    (self.span_from(b, *count, name.as_deref(), false), b)
                }
                _ => (b - 1, b),
            }),
            (None, None) => Err(match (start, end) {
                (GridLine::Span { count, name: None }, _) => *count,
                (GridLine::Span { .. }, _) => 1,
                (_, GridLine::Span { count, name: None }) => *count,
                _ => 1,
            }),
        }
    }
}

// ---------------------------------------------------------------------------
// Placement.

/// A half-open range of grid lines.
type LineRange = (i32, i32);

/// An item's resolved placement in one axis: definite lines, or the span
/// to auto-place.
type AxisPlacement = Result<LineRange, u32>;

/// Where an item sits: line ranges in explicit line indices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Area {
    rows: (i32, i32),
    columns: (i32, i32),
}

/// Places items (§8.5). `placements` holds each item's (row, column)
/// resolution. Returns each item's area in explicit line indices.
fn place_items(
    placements: &[(AxisPlacement, AxisPlacement)],
    explicit_rows: i32,
    explicit_columns: i32,
    flow: AutoFlow,
) -> Vec<Area> {
    // Work in (along, across) coordinates: "along" grows as items are
    // auto-placed (rows in a row flow), "across" is filled first.
    let swap = |pair: (AxisPlacement, AxisPlacement)| {
        if flow.column { (pair.1, pair.0) } else { pair }
    };
    let items: Vec<_> = placements.iter().map(|pair| swap(*pair)).collect();
    let explicit_across = if flow.column {
        explicit_rows
    } else {
        explicit_columns
    };
    let mut occupied: HashSet<(i32, i32)> = HashSet::new();
    let free = |occupied: &HashSet<(i32, i32)>, along: (i32, i32), across: (i32, i32)| {
        (along.0..along.1).all(|a| (across.0..across.1).all(|c| !occupied.contains(&(a, c))))
    };
    let mark = |occupied: &mut HashSet<(i32, i32)>, along: (i32, i32), across: (i32, i32)| {
        for a in along.0..along.1 {
            for c in across.0..across.1 {
                occupied.insert((a, c));
            }
        }
    };
    let mut areas: Vec<Option<(LineRange, LineRange)>> = vec![None; items.len()];
    let across_min = items
        .iter()
        .filter_map(|(_, across)| across.as_ref().ok().map(|range| range.0))
        .fold(0, i32::min);
    let along_min = items
        .iter()
        .filter_map(|(along, _)| along.as_ref().ok().map(|range| range.0))
        .fold(0, i32::min);
    // 1. Items with definite positions in both axes.
    for (index, (along, across)) in items.iter().enumerate() {
        if let (Ok(along), Ok(across)) = (along, across) {
            mark(&mut occupied, *along, *across);
            areas[index] = Some((*along, *across));
        }
    }
    // 2. Items locked to a row (column in a column flow).
    let mut cursors: HashMap<i32, i32> = HashMap::new();
    for (index, (along, across)) in items.iter().enumerate() {
        let (Ok(along), Err(span)) = (along, across) else {
            continue;
        };
        let span = *span as i32;
        let mut start = if flow.dense {
            across_min
        } else {
            cursors.get(&along.0).copied().unwrap_or(across_min)
        };
        while !free(&occupied, *along, (start, start + span)) {
            start += 1;
        }
        mark(&mut occupied, *along, (start, start + span));
        cursors.insert(along.0, start + span);
        areas[index] = Some((*along, (start, start + span)));
    }
    // 3. The implicit grid's extent in the across axis.
    let mut across_max = explicit_across;
    for (_, across) in areas.iter().flatten() {
        across_max = across_max.max(across.1);
    }
    for (_, across) in &items {
        match across {
            Ok(range) => across_max = across_max.max(range.1),
            Err(span) => across_max = across_max.max(across_min + *span as i32),
        }
    }
    // 4. Everything else, with the auto-placement cursor.
    let mut cursor = (along_min, across_min);
    for (index, (along, across)) in items.iter().enumerate() {
        if areas[index].is_some() {
            continue;
        }
        let Err(along_span) = along else {
            continue;
        };
        let along_span = *along_span as i32;
        match across {
            Ok(across) => {
                if flow.dense {
                    cursor.0 = along_min;
                } else if across.0 < cursor.1 {
                    cursor.0 += 1;
                }
                cursor.1 = across.0;
                while !free(&occupied, (cursor.0, cursor.0 + along_span), *across) {
                    cursor.0 += 1;
                }
                let along = (cursor.0, cursor.0 + along_span);
                mark(&mut occupied, along, *across);
                areas[index] = Some((along, *across));
            }
            Err(across_span) => {
                let across_span = *across_span as i32;
                if flow.dense {
                    cursor = (along_min, across_min);
                }
                loop {
                    if cursor.1 + across_span > across_max {
                        cursor.0 += 1;
                        cursor.1 = across_min;
                        continue;
                    }
                    let along = (cursor.0, cursor.0 + along_span);
                    let range = (cursor.1, cursor.1 + across_span);
                    if free(&occupied, along, range) {
                        mark(&mut occupied, along, range);
                        areas[index] = Some((along, range));
                        break;
                    }
                    cursor.1 += 1;
                }
            }
        }
    }
    areas
        .into_iter()
        .map(|area| {
            let (along, across) = area.expect("every item is placed");
            if flow.column {
                Area {
                    rows: across,
                    columns: along,
                }
            } else {
                Area {
                    rows: along,
                    columns: across,
                }
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Track sizing.

/// A sizing function with percentages resolved (or turned into `auto`).
#[derive(Debug, Clone, Copy, PartialEq)]
enum Sizing {
    Fixed(f32),
    Flex(f32),
    MinContent,
    MaxContent,
    Auto,
}

impl Sizing {
    fn resolve(breadth: Breadth, basis: Option<f32>) -> Self {
        match breadth {
            Breadth::Fixed(dimension) => dimension
                .resolve(basis)
                .filter(|px| px.is_finite())
                .map_or(Self::Auto, |px| Self::Fixed(px.max(0.0))),
            Breadth::Flex(flex) => Self::Flex(flex),
            Breadth::MinContent => Self::MinContent,
            Breadth::MaxContent => Self::MaxContent,
            Breadth::Auto => Self::Auto,
        }
    }

    fn is_intrinsic(self) -> bool {
        matches!(self, Self::MinContent | Self::MaxContent | Self::Auto)
    }
}

/// A track during sizing.
#[derive(Debug, Clone)]
struct Track {
    min: Sizing,
    max: Sizing,
    /// The resolved `fit-content()` argument.
    fit: Option<f32>,
    base: f32,
    limit: f32,
    infinitely_growable: bool,
    /// An empty `auto-fit` track, which collapses with its gutters.
    collapsed: bool,
}

impl Track {
    fn new(sizing: &TrackSizing, basis: Option<f32>, collapsed: bool) -> Self {
        let mut min = Sizing::resolve(sizing.min, basis);
        let mut max = Sizing::resolve(sizing.max, basis);
        let fit = sizing
            .fit_content
            .and_then(|limit| limit.resolve(basis))
            .map(|limit| limit.max(0.0));
        if collapsed {
            (min, max) = (Sizing::Fixed(0.0), Sizing::Fixed(0.0));
        }
        if matches!(min, Sizing::Flex(_)) {
            min = Sizing::Auto;
        }
        Self {
            min,
            max,
            fit,
            base: 0.0,
            limit: f32::INFINITY,
            infinitely_growable: false,
            collapsed,
        }
    }

    fn flex(&self) -> Option<f32> {
        match self.max {
            Sizing::Flex(flex) => Some(flex),
            _ => None,
        }
    }
}

/// The space tracks are sized into.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Space {
    Definite(f32),
    MinContent,
    MaxContent,
}

/// One item's contributions to the tracks it spans in one axis, as outer
/// sizes (margins included).
#[derive(Debug, Clone, Copy)]
struct Contribution {
    start: usize,
    span: usize,
    min_content: f32,
    max_content: f32,
    /// The outer `min-width` / `min-height` when it is not `auto`.
    specified_min: Option<f32>,
    /// Whether an `auto` minimum is content-based (not a scroll container).
    content_min: bool,
}

/// The sum of gutters between `span` adjacent tracks.
fn gutters(span: usize, gap: f32) -> f32 {
    gap * span.saturating_sub(1) as f32
}

/// Which size a distribution round grows.
#[derive(Clone, Copy, PartialEq)]
enum Target {
    Base,
    Limit,
}

/// Distributes extra space for `items` to the `affected` tracks they span
/// (§11.5.1), growing base sizes or growth limits.
fn distribute(
    tracks: &mut [Track],
    items: &[(Contribution, f32)],
    gap: f32,
    target: Target,
    affected: impl Fn(&Track) -> bool,
    beyond: impl Fn(&Track) -> bool,
    proportional: bool,
) {
    let mut planned: Vec<Option<f32>> = vec![None; tracks.len()];
    for (item, size) in items {
        let range = item.start..item.start + item.span;
        let indices: Vec<usize> = range.clone().filter(|&t| affected(&tracks[t])).collect();
        if indices.is_empty() {
            continue;
        }
        let current = |track: &Track| match target {
            Target::Base => track.base,
            Target::Limit if track.limit.is_finite() => track.limit,
            Target::Limit => track.base,
        };
        let spanned: f32 =
            range.clone().map(|t| current(&tracks[t])).sum::<f32>() + gutters(item.span, gap);
        let mut space = (size - spanned).max(0.0);
        let mut incurred = vec![0.0_f32; indices.len()];
        for &t in &indices {
            planned[t].get_or_insert(0.0);
        }
        if space <= 0.0 {
            continue;
        }
        // How far each track may grow before it is frozen.
        let caps: Vec<f32> = indices
            .iter()
            .map(|&t| {
                let track = &tracks[t];
                match target {
                    Target::Base => {
                        let limit = track
                            .fit
                            .map_or(track.limit, |fit| track.limit.min(fit.max(track.base)));
                        (limit - track.base).max(0.0)
                    }
                    Target::Limit if track.limit.is_finite() && !track.infinitely_growable => 0.0,
                    Target::Limit => match track.fit {
                        Some(fit) => (fit - current(track)).max(0.0),
                        None => f32::INFINITY,
                    },
                }
            })
            .collect();
        let weights: Vec<f32> = indices
            .iter()
            .map(|&t| {
                if proportional {
                    tracks[t].flex().unwrap_or(0.0)
                } else {
                    1.0
                }
            })
            .collect();
        let weighted = proportional && weights.iter().sum::<f32>() > 0.0;
        let share_out = |space: &mut f32, incurred: &mut [f32], caps: &[f32], eligible: &[bool]| {
            let mut frozen: Vec<bool> = eligible.iter().map(|e| !e).collect();
            for _ in 0..=incurred.len() {
                if *space <= 1e-4 || frozen.iter().all(|f| *f) {
                    break;
                }
                let total: f32 = (0..incurred.len())
                    .filter(|&i| !frozen[i])
                    .map(|i| if weighted { weights[i] } else { 1.0 })
                    .sum();
                if total <= 0.0 {
                    break;
                }
                let available = *space;
                let mut used = 0.0;
                for i in 0..incurred.len() {
                    if frozen[i] {
                        continue;
                    }
                    let weight = if weighted { weights[i] } else { 1.0 };
                    let share = available * weight / total;
                    let room = caps[i] - incurred[i];
                    if share >= room {
                        incurred[i] += room.max(0.0);
                        used += room.max(0.0);
                        frozen[i] = true;
                    } else {
                        incurred[i] += share;
                        used += share;
                    }
                }
                *space -= used;
            }
        };
        let all = vec![true; indices.len()];
        share_out(&mut space, &mut incurred, &caps, &all);
        if space > 1e-4 {
            let mut eligible: Vec<bool> = indices.iter().map(|&t| beyond(&tracks[t])).collect();
            if !eligible.iter().any(|e| *e) {
                eligible = all.clone();
            }
            // Beyond the limits, fit-content tracks stop at their argument.
            let unbounded: Vec<f32> = indices
                .iter()
                .zip(&incurred)
                .map(|(&t, done)| match (target, tracks[t].fit) {
                    (Target::Limit, Some(fit)) => (fit - current(&tracks[t])).max(*done),
                    _ => f32::INFINITY,
                })
                .collect();
            share_out(&mut space, &mut incurred, &unbounded, &eligible);
        }
        for (i, &t) in indices.iter().enumerate() {
            let entry = planned[t].get_or_insert(0.0);
            *entry = entry.max(incurred[i]);
        }
    }
    for (t, increase) in planned.into_iter().enumerate() {
        let Some(increase) = increase else { continue };
        let track = &mut tracks[t];
        match target {
            Target::Base => track.base += increase,
            Target::Limit => {
                if track.limit.is_finite() {
                    track.limit += increase;
                } else {
                    track.limit = track.base + increase;
                    track.infinitely_growable = true;
                }
            }
        }
    }
}

/// Finds the size of one `fr` (§11.7.1) for `tracks` filling `space`.
fn fr_size(tracks: &[&Track], space: f32, gap: f32) -> f32 {
    let mut inflexible: Vec<bool> = tracks.iter().map(|track| track.flex().is_none()).collect();
    let gaps = gutters(tracks.iter().filter(|track| !track.collapsed).count(), gap);
    for _ in 0..=tracks.len() {
        let leftover = space
            - gaps
            - tracks
                .iter()
                .zip(&inflexible)
                .filter(|(_, inflexible)| **inflexible)
                .map(|(track, _)| track.base)
                .sum::<f32>();
        let flex: f32 = tracks
            .iter()
            .zip(&inflexible)
            .filter(|(_, inflexible)| !**inflexible)
            .filter_map(|(track, _)| track.flex())
            .sum::<f32>()
            .max(1.0);
        let hypothetical = leftover / flex;
        let mut changed = false;
        for (i, track) in tracks.iter().enumerate() {
            if !inflexible[i]
                && let Some(factor) = track.flex()
                && track.base > hypothetical * factor
            {
                inflexible[i] = true;
                changed = true;
            }
        }
        if !changed {
            return hypothetical.max(0.0);
        }
    }
    0.0
}

/// The used sizes of one axis' tracks (§11.3–§11.8).
///
/// `stretch` says whether the content distribution is `normal` or
/// `stretch`, which grows `auto` tracks into leftover space;
/// `bounds` are the container's definite minimum and maximum inner sizes,
/// which an indefinite flex fraction is clamped to fill.
fn size_tracks(
    tracks: &mut [Track],
    items: &[Contribution],
    space: Space,
    gap: f32,
    stretch: bool,
    bounds: (Option<f32>, Option<f32>),
) {
    // §11.4: initialize.
    for track in tracks.iter_mut() {
        track.base = match track.min {
            Sizing::Fixed(px) => px,
            _ => 0.0,
        };
        track.limit = match track.max {
            Sizing::Fixed(px) => px,
            _ => f32::INFINITY,
        };
        if track.limit < track.base {
            track.limit = track.base;
        }
    }
    let crosses_flex = |item: &Contribution, tracks: &[Track]| {
        tracks[item.start..item.start + item.span]
            .iter()
            .any(|track| track.flex().is_some())
    };
    // The minimum contribution (§6.6): the specified minimum, or the
    // content-based minimum when the item spans an `auto` minimum track
    // (and no flexible track if it spans several), clamped by fixed
    // maximums.
    let minimum = |item: &Contribution, tracks: &[Track]| {
        if let Some(specified) = item.specified_min {
            return specified;
        }
        let spanned = &tracks[item.start..item.start + item.span];
        if !item.content_min
            || !spanned.iter().any(|track| track.min == Sizing::Auto)
            || (item.span > 1 && spanned.iter().any(|track| track.flex().is_some()))
        {
            return 0.0;
        }
        let fixed_max: Option<f32> = spanned
            .iter()
            .map(|track| match track.max {
                Sizing::Fixed(px) => Some(px),
                _ => None,
            })
            .sum::<Option<f32>>()
            .map(|sum| sum + gutters(item.span, gap));
        fixed_max.map_or(item.min_content, |max| item.min_content.min(max))
    };
    // A contribution limited by fixed maximums (for `auto` minimums under
    // an intrinsic constraint), but never below the minimum contribution.
    let limited = |size: f32, item: &Contribution, tracks: &[Track]| {
        let spanned = &tracks[item.start..item.start + item.span];
        let cap: Option<f32> = spanned
            .iter()
            .map(|track| match (track.max, track.fit) {
                (Sizing::Fixed(px), _) => Some(px),
                (_, Some(fit)) => Some(fit),
                _ => None,
            })
            .sum::<Option<f32>>()
            .map(|sum| sum + gutters(item.span, gap));
        let minimum = minimum(item, tracks);
        cap.map_or(size, |cap| size.min(cap)).max(minimum)
    };
    let intrinsic_space = matches!(space, Space::MinContent | Space::MaxContent);
    // §11.5: resolve intrinsic sizes, by span, for items not crossing
    // flexible tracks.
    let max_span = items.iter().map(|item| item.span).max().unwrap_or(0);
    for span in 1..=max_span {
        let group: Vec<&Contribution> = items
            .iter()
            .filter(|item| item.span == span && !crosses_flex(item, tracks))
            .collect();
        if group.is_empty() {
            continue;
        }
        let sized = |f: &dyn Fn(&Contribution, &[Track]) -> f32, tracks: &[Track]| {
            group
                .iter()
                .map(|item| (**item, f(item, tracks)))
                .collect::<Vec<_>>()
        };
        // Intrinsic minimums.
        let sizes = sized(
            &|item, tracks| {
                if intrinsic_space {
                    limited(item.min_content, item, tracks)
                } else {
                    minimum(item, tracks)
                }
            },
            tracks,
        );
        distribute(
            tracks,
            &sizes,
            gap,
            Target::Base,
            |track| track.min.is_intrinsic(),
            |track| track.max.is_intrinsic(),
            false,
        );
        // Content-based minimums.
        let sizes = sized(&|item, _| item.min_content, tracks);
        distribute(
            tracks,
            &sizes,
            gap,
            Target::Base,
            |track| matches!(track.min, Sizing::MinContent | Sizing::MaxContent),
            |track| track.max.is_intrinsic(),
            false,
        );
        // Max-content minimums.
        let under_max = space == Space::MaxContent;
        let sizes = sized(
            &|item, tracks| {
                if under_max {
                    limited(item.max_content, item, tracks)
                } else {
                    item.max_content
                }
            },
            tracks,
        );
        distribute(
            tracks,
            &sizes,
            gap,
            Target::Base,
            |track| track.min == Sizing::MaxContent || (under_max && track.min == Sizing::Auto),
            |track| matches!(track.max, Sizing::MaxContent | Sizing::Auto),
            false,
        );
        for track in tracks.iter_mut() {
            if track.limit < track.base {
                track.limit = track.base;
            }
        }
        // Intrinsic maximums.
        let sizes = sized(&|item, _| item.min_content, tracks);
        distribute(
            tracks,
            &sizes,
            gap,
            Target::Limit,
            |track| track.max.is_intrinsic(),
            |_| true,
            false,
        );
        // Max-content maximums.
        let sizes = sized(&|item, _| item.max_content, tracks);
        distribute(
            tracks,
            &sizes,
            gap,
            Target::Limit,
            |track| matches!(track.max, Sizing::MaxContent | Sizing::Auto),
            |_| true,
            false,
        );
        for track in tracks.iter_mut() {
            if let Some(fit) = track.fit
                && track.limit.is_finite()
            {
                track.limit = track.limit.min(fit.max(track.base));
            }
            if track.limit < track.base {
                track.limit = track.base;
            }
        }
    }
    // Items crossing flexible tracks grow only those tracks' base sizes,
    // in proportion to their flex factors.
    let flexed: Vec<(Contribution, f32)> = items
        .iter()
        .filter(|item| crosses_flex(item, tracks))
        .map(|item| {
            let size = match space {
                Space::MinContent => limited(item.min_content, item, tracks),
                Space::MaxContent => limited(item.max_content, item, tracks),
                Space::Definite(_) => minimum(item, tracks),
            };
            (*item, size)
        })
        .collect();
    if !flexed.is_empty() {
        distribute(
            tracks,
            &flexed,
            gap,
            Target::Base,
            |track| track.flex().is_some() && track.min.is_intrinsic(),
            |track| track.flex().is_some(),
            true,
        );
    }
    for track in tracks.iter_mut() {
        if !track.limit.is_finite() || track.limit < track.base {
            track.limit = track.base;
        }
    }
    let total = |tracks: &[Track]| {
        tracks.iter().map(|track| track.base).sum::<f32>()
            + gutters(tracks.iter().filter(|track| !track.collapsed).count(), gap)
    };
    // §11.6: maximize tracks.
    match space {
        Space::Definite(available) => {
            let mut free = available - total(tracks);
            for _ in 0..=tracks.len() {
                if free <= 1e-4 {
                    break;
                }
                let growable: Vec<usize> = (0..tracks.len())
                    .filter(|&t| tracks[t].limit > tracks[t].base + 1e-4)
                    .collect();
                if growable.is_empty() {
                    break;
                }
                let share = free / growable.len() as f32;
                for t in growable {
                    let grow = share.min(tracks[t].limit - tracks[t].base);
                    tracks[t].base += grow;
                    free -= grow;
                }
            }
        }
        Space::MaxContent => {
            for track in tracks.iter_mut() {
                track.base = track.limit;
            }
        }
        Space::MinContent => {}
    }
    // §11.7: expand flexible tracks.
    if tracks.iter().any(|track| track.flex().is_some()) {
        let all: Vec<&Track> = tracks.iter().collect();
        let fraction = match space {
            Space::MinContent => 0.0,
            Space::Definite(available) => fr_size(&all, available, gap),
            Space::MaxContent => {
                let mut fraction = tracks
                    .iter()
                    .filter_map(|track| {
                        track.flex().map(|flex| {
                            if flex > 1.0 {
                                track.base / flex
                            } else {
                                track.base
                            }
                        })
                    })
                    .fold(0.0_f32, f32::max);
                for item in items.iter().filter(|item| crosses_flex(item, tracks)) {
                    let spanned: Vec<&Track> =
                        tracks[item.start..item.start + item.span].iter().collect();
                    fraction = fraction.max(fr_size(&spanned, item.max_content, gap));
                }
                // Fill (or stay within) the container's definite min/max.
                let size_with = |fraction: f32| {
                    tracks
                        .iter()
                        .map(|track| match track.flex() {
                            Some(flex) => track.base.max(fraction * flex),
                            None => track.base,
                        })
                        .sum::<f32>()
                        + gutters(tracks.iter().filter(|track| !track.collapsed).count(), gap)
                };
                if let Some(min) = bounds.0
                    && size_with(fraction) < min
                {
                    fraction = fr_size(&all, min, gap);
                }
                if let Some(max) = bounds.1
                    && size_with(fraction) > max
                {
                    fraction = fr_size(&all, max, gap);
                }
                fraction
            }
        };
        for track in tracks.iter_mut() {
            if let Some(flex) = track.flex() {
                track.base = track.base.max(fraction * flex);
            }
        }
    }
    // §11.8: stretch `auto` tracks into the remaining definite space.
    let stretch_space = match space {
        Space::Definite(available) => Some(available),
        _ => bounds.0,
    };
    if stretch && let Some(available) = stretch_space {
        let free = available - total(tracks);
        let auto: Vec<usize> = (0..tracks.len())
            .filter(|&t| tracks[t].max == Sizing::Auto && !tracks[t].collapsed)
            .collect();
        if free > 0.0 && !auto.is_empty() {
            let share = free / auto.len() as f32;
            for t in auto {
                tracks[t].base += share;
            }
        }
    }
}

/// Track start offsets for `sizes`, after distributing the leftover space
/// of `container` by the content-distribution value `align` (§10.5).
/// Returns each track's start; collapsed tracks get no gutters.
fn track_positions(tracks: &[Track], gap: f32, container: f32, align: &str) -> Vec<f32> {
    let visible = tracks.iter().filter(|track| !track.collapsed).count();
    let used: f32 = tracks.iter().map(|track| track.base).sum::<f32>() + gutters(visible, gap);
    let free = container - used;
    let (safe, value) = strip_overflow(align);
    let count = visible as f32;
    let (leading, between) = match value {
        _ if safe && free < 0.0 => (0.0, 0.0),
        "center" => (free / 2.0, 0.0),
        "end" | "flex-end" | "right" => (free, 0.0),
        _ if free <= 0.0 => (0.0, 0.0),
        "space-between" if visible > 1 => (0.0, free / (count - 1.0)),
        "space-between" => (0.0, 0.0),
        "space-around" if visible > 0 => (free / (2.0 * count), free / count),
        "space-evenly" if visible > 0 => (free / (count + 1.0), free / (count + 1.0)),
        _ => (0.0, 0.0),
    };
    let mut positions = Vec::with_capacity(tracks.len());
    let mut cursor = leading;
    let mut seen = false;
    for track in tracks {
        if !track.collapsed {
            if seen {
                cursor += gap + between;
            }
            seen = true;
        }
        positions.push(cursor);
        cursor += track.base;
    }
    positions
}

/// Splits a `safe` / `unsafe` overflow keyword off an alignment value.
fn strip_overflow(value: &str) -> (bool, &str) {
    if let Some(rest) = value.strip_prefix("safe ") {
        (true, rest)
    } else if let Some(rest) = value.strip_prefix("unsafe ") {
        (false, rest)
    } else {
        (false, value)
    }
}

/// A self-alignment value reduced to what layout does with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelfAlign {
    /// `normal` / `stretch`: fill the area when the size is `auto`.
    Stretch,
    /// `normal` for replaced items, which keep their size at the start.
    Normal,
    Start,
    Center,
    End,
}

/// The effective self-alignment of an item from its own value and its
/// container's `*-items` default, and whether it is `safe`.
fn self_alignment(own: &str, default: &str) -> (SelfAlign, bool) {
    let value = if own == "auto" { default } else { own };
    let value = value
        .trim_start_matches("legacy ")
        .trim_end_matches(" legacy");
    let (safe, value) = strip_overflow(value);
    let align = match value {
        "normal" | "legacy" => SelfAlign::Normal,
        "stretch" => SelfAlign::Stretch,
        "center" => SelfAlign::Center,
        "end" | "self-end" | "flex-end" | "right" => SelfAlign::End,
        _ => SelfAlign::Start,
    };
    (align, safe)
}

/// The offset of an item's margin box in its area along one axis, from its
/// alignment and `auto` margins.
fn align_offset(free: f32, align: SelfAlign, safe: bool, auto: (bool, bool)) -> f32 {
    match auto {
        (true, true) => return free.max(0.0) / 2.0,
        (true, false) => return free.max(0.0),
        (false, true) => return 0.0,
        (false, false) => {}
    }
    if safe && free < 0.0 {
        return 0.0;
    }
    match align {
        SelfAlign::Center => free / 2.0,
        SelfAlign::End => free,
        SelfAlign::Stretch | SelfAlign::Normal | SelfAlign::Start => 0.0,
    }
}

// ---------------------------------------------------------------------------
// The grid of a container, ready for sizing.

/// The space a grid has in one axis.
#[derive(Debug, Clone, Copy, Default)]
struct AxisSpace {
    /// The definite content size, which percentages resolve against.
    definite: Option<f32>,
    /// The size automatic repetitions fill: the definite or maximum size.
    repeat_max: Option<f32>,
    /// The definite minimum size automatic repetitions must reach when
    /// there is no maximum.
    repeat_min: Option<f32>,
}

/// A container's items placed in its implicit grid.
struct PlacedGrid<'a> {
    items: Vec<&'a BlockBox>,
    /// Each item's area as zero-based track indices into the implicit grid.
    areas: Vec<Area>,
    rows: Vec<Track>,
    columns: Vec<Track>,
    /// The explicit line index of the implicit grid's first line, per axis.
    row_origin: i32,
    column_origin: i32,
    row_lines: Lines,
    column_lines: Lines,
}

/// The tracks of one axis of the implicit grid from `origin` to `end`
/// (explicit line indices).
fn implicit_tracks(
    explicit: &ExplicitAxis,
    auto: &[TrackSizing],
    origin: i32,
    end: i32,
    basis: Option<f32>,
    used: &[bool],
) -> Vec<Track> {
    let template_len = explicit.tracks.len() as i32;
    let auto_count = auto.len().max(1) as i32;
    let auto_at = |index: i32| {
        auto.get(index as usize)
            .copied()
            .unwrap_or(TrackSizing::AUTO)
    };
    (origin..end)
        .map(|k| {
            let sizing = if (0..template_len).contains(&k) {
                explicit.tracks[k as usize]
            } else if k >= template_len {
                auto_at((k - template_len) % auto_count)
            } else {
                auto_at(auto_count - 1 - ((-k - 1) % auto_count))
            };
            let collapsed = k >= 0
                && explicit
                    .auto_fit
                    .as_ref()
                    .is_some_and(|range| range.contains(&(k as usize)))
                && !used[(k - origin) as usize];
            Track::new(&sizing, basis, collapsed)
        })
        .collect()
}

impl Context<'_> {
    /// Builds the explicit grid of a container and places its items.
    /// `width`/`height` are the definite content sizes (or the definite
    /// maximums when measuring) used for automatic repetitions.
    fn place_grid<'a>(
        &self,
        items: Vec<&'a BlockBox>,
        style: &ComputedStyle,
        width: AxisSpace,
        height: AxisSpace,
    ) -> PlacedGrid<'a> {
        let grid = &style.grid;
        let column_gap = grid
            .column_gap
            .resolve(width.definite)
            .unwrap_or(0.0)
            .max(0.0);
        let row_gap = grid
            .row_gap
            .resolve(height.definite)
            .unwrap_or(0.0)
            .max(0.0);
        let mut columns = expand_template(
            &grid.columns,
            width.repeat_max,
            width.repeat_min,
            column_gap,
        );
        let mut rows = expand_template(&grid.rows, height.repeat_max, height.repeat_min, row_gap);
        if let Some(areas) = &grid.areas {
            columns.count = columns.count.max(areas.columns);
            rows.count = rows.count.max(areas.rows);
            columns
                .names
                .resize(columns.count.max(columns.tracks.len()) + 1, Vec::new());
            rows.names
                .resize(rows.count.max(rows.tracks.len()) + 1, Vec::new());
        }
        let row_lines = Lines::new(&rows, grid.areas.as_ref(), true);
        let column_lines = Lines::new(&columns, grid.areas.as_ref(), false);
        let placements: Vec<_> = items
            .iter()
            .map(|item| {
                let own = &item.style.grid;
                (
                    row_lines.resolve(&own.row_start, &own.row_end),
                    column_lines.resolve(&own.column_start, &own.column_end),
                )
            })
            .collect();
        let areas = place_items(
            &placements,
            rows.count as i32,
            columns.count as i32,
            grid.auto_flow,
        );
        let row_origin = areas.iter().map(|area| area.rows.0).fold(0, i32::min);
        let row_end = areas
            .iter()
            .map(|area| area.rows.1)
            .fold(rows.count as i32, i32::max);
        let column_origin = areas.iter().map(|area| area.columns.0).fold(0, i32::min);
        let column_end = areas
            .iter()
            .map(|area| area.columns.1)
            .fold(columns.count as i32, i32::max);
        let mut used_rows = vec![false; (row_end - row_origin) as usize];
        let mut used_columns = vec![false; (column_end - column_origin) as usize];
        for area in &areas {
            for row in area.rows.0..area.rows.1 {
                used_rows[(row - row_origin) as usize] = true;
            }
            for column in area.columns.0..area.columns.1 {
                used_columns[(column - column_origin) as usize] = true;
            }
        }
        let areas = areas
            .into_iter()
            .map(|area| Area {
                rows: (area.rows.0 - row_origin, area.rows.1 - row_origin),
                columns: (
                    area.columns.0 - column_origin,
                    area.columns.1 - column_origin,
                ),
            })
            .collect();
        PlacedGrid {
            items,
            areas,
            rows: implicit_tracks(
                &rows,
                &grid.auto_rows,
                row_origin,
                row_end,
                height.definite,
                &used_rows,
            ),
            columns: implicit_tracks(
                &columns,
                &grid.auto_columns,
                column_origin,
                column_end,
                width.definite,
                &used_columns,
            ),
            row_origin,
            column_origin,
            row_lines,
            column_lines,
        }
    }

    /// The column contributions of a grid's items.
    fn column_contributions(&self, grid: &PlacedGrid<'_>) -> Vec<Contribution> {
        grid.items
            .iter()
            .zip(&grid.areas)
            .map(|(item, area)| {
                let (min_content, max_content) = self.intrinsic_outer_sizes(item);
                let style = &item.style;
                let outer = style.outer_edges(None).horizontal()
                    + style.margin.left.resolve_or_zero(None)
                    + style.margin.right.resolve_or_zero(None);
                let specified_min = (!style.min_width_auto)
                    .then(|| style.content_width_for(style.min_width, None))
                    .flatten()
                    .map(|min| min + outer);
                Contribution {
                    start: area.columns.0 as usize,
                    span: (area.columns.1 - area.columns.0) as usize,
                    min_content,
                    max_content,
                    specified_min,
                    content_min: !style.scroll_container,
                }
            })
            .collect()
    }

    /// The grid container's min-content and max-content content widths:
    /// its columns sized under each constraint (CSS Grid 1 §12.1).
    pub(crate) fn grid_intrinsic_sizes(
        &self,
        list: &[BlockBox],
        style: &ComputedStyle,
    ) -> (f32, f32) {
        let items = in_flow_items(list);
        let max_width = style.content_width_for(style.max_width, None);
        let min_width = style
            .content_width_for(style.min_width, None)
            .filter(|min| *min > 0.0);
        let grid = self.place_grid(
            items,
            style,
            AxisSpace {
                definite: None,
                repeat_max: max_width,
                repeat_min: min_width,
            },
            AxisSpace::default(),
        );
        let contributions = self.column_contributions(&grid);
        let gap = style.grid.column_gap.resolve(None).unwrap_or(0.0).max(0.0);
        let measure = |space: Space| {
            let mut tracks = grid.columns.clone();
            size_tracks(&mut tracks, &contributions, space, gap, false, (None, None));
            tracks.iter().map(|track| track.base).sum::<f32>()
                + gutters(tracks.iter().filter(|track| !track.collapsed).count(), gap)
        };
        let min_content = measure(Space::MinContent);
        let max_content = measure(Space::MaxContent).max(min_content);
        log::trace!("grid intrinsic widths: min-content {min_content}, max-content {max_content}");
        (min_content, max_content)
    }

    /// Lays out a grid container's children (§11) in its content box
    /// `width` wide and, when definite, `height` tall. Fragments are pushed
    /// onto `children` relative to the content-box origin.
    ///
    /// `bounds` are the container's definite min and max content heights,
    /// and `padding` its padding widths, which bound the containing block
    /// of absolutely positioned children.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn layout_grid(
        &self,
        list: &[BlockBox],
        width: f32,
        height: Option<f32>,
        bounds: (Option<f32>, Option<f32>),
        padding: Edges,
        style: &ComputedStyle,
        children: &mut Vec<LayoutBox>,
    ) -> FlowResult {
        let grid_style = &style.grid;
        let items = in_flow_items(list);
        let absolute: Vec<&BlockBox> = list
            .iter()
            .filter(|child| child.style.is_absolutely_positioned())
            .collect();
        let mut grid = self.place_grid(
            items,
            style,
            AxisSpace {
                definite: Some(width),
                repeat_max: Some(width),
                repeat_min: None,
            },
            AxisSpace {
                definite: height,
                repeat_max: height.or(bounds.1),
                repeat_min: bounds.0,
            },
        );
        let column_gap = grid_style
            .column_gap
            .resolve(Some(width))
            .unwrap_or(0.0)
            .max(0.0);
        let row_gap = grid_style.row_gap.resolve(height).unwrap_or(0.0).max(0.0);
        log::trace!(
            "grid: {} items in {} rows x {} columns",
            grid.items.len(),
            grid.rows.len(),
            grid.columns.len()
        );

        // Columns.
        let contributions = self.column_contributions(&grid);
        let stretches = |value: &str| matches!(value, "normal" | "stretch");
        size_tracks(
            &mut grid.columns,
            &contributions,
            Space::Definite(width),
            column_gap,
            stretches(&grid_style.justify_content),
            (None, None),
        );
        let column_positions = track_positions(
            &grid.columns,
            column_gap,
            width,
            &grid_style.justify_content,
        );
        let span_extent = |positions: &[f32], tracks: &[Track], range: (i32, i32)| {
            let (start, end) = (range.0 as usize, range.1 as usize);
            let first = positions[start];
            let last = positions[end - 1] + tracks[end - 1].base;
            (first, (last - first).max(0.0))
        };

        // Lay each item out at its column area's width to find its height.
        let sizings: Vec<ItemSizing> = grid
            .items
            .iter()
            .zip(&grid.areas)
            .map(|(item, area)| {
                let (_, area_width) = span_extent(&column_positions, &grid.columns, area.columns);
                self.item_sizing(item, style, area_width)
            })
            .collect();
        let mut results: Vec<Option<BlockResult>> = grid
            .items
            .iter()
            .zip(&grid.areas)
            .zip(&sizings)
            .map(|((item, area), sizing)| {
                let (_, area_width) = span_extent(&column_positions, &grid.columns, area.columns);
                Some(self.layout_grid_item(item, area_width, None, sizing.width, None))
            })
            .collect();

        // Rows.
        let row_contributions: Vec<Contribution> = grid
            .items
            .iter()
            .zip(&grid.areas)
            .zip(&results)
            .map(|((item, area), result)| {
                let result = result.as_ref().expect("every item is laid out");
                let item_style = &item.style;
                let margins = item_style.margin.top.resolve_or_zero(Some(width))
                    + item_style.margin.bottom.resolve_or_zero(Some(width));
                let outer = result.fragment.rect.height + margins;
                let specified_min = (!item_style.min_height_auto)
                    .then(|| {
                        item_style.content_height_for(item_style.min_height, Some(width), None)
                    })
                    .flatten()
                    .map(|min| min + item_style.outer_edges(Some(width)).vertical() + margins);
                Contribution {
                    start: area.rows.0 as usize,
                    span: (area.rows.1 - area.rows.0) as usize,
                    min_content: outer,
                    max_content: outer,
                    specified_min,
                    content_min: !item_style.scroll_container,
                }
            })
            .collect();
        let row_space = height.map_or(Space::MaxContent, Space::Definite);
        size_tracks(
            &mut grid.rows,
            &row_contributions,
            row_space,
            row_gap,
            stretches(&grid_style.align_content),
            bounds,
        );
        let rows_used: f32 = grid.rows.iter().map(|track| track.base).sum::<f32>()
            + gutters(
                grid.rows.iter().filter(|track| !track.collapsed).count(),
                row_gap,
            );
        let inner_height = height.unwrap_or_else(|| {
            rows_used.max(bounds.0.unwrap_or(0.0)).min(
                bounds
                    .1
                    .unwrap_or(f32::INFINITY)
                    .max(bounds.0.unwrap_or(0.0)),
            )
        });
        let row_positions =
            track_positions(&grid.rows, row_gap, inner_height, &grid_style.align_content);

        // Final layout and alignment of each item in its area.
        let mut placed = Vec::with_capacity(grid.items.len());
        let mut absolutes = Vec::new();
        for (index, item) in grid.items.iter().enumerate() {
            let area = grid.areas[index];
            let (x, area_width) = span_extent(&column_positions, &grid.columns, area.columns);
            let (y, area_height) = span_extent(&row_positions, &grid.rows, area.rows);
            let item_style = &item.style;
            let basis = Some(width);
            let margin = Edges {
                top: item_style.margin.top.resolve_or_zero(basis),
                right: item_style.margin.right.resolve_or_zero(basis),
                bottom: item_style.margin.bottom.resolve_or_zero(basis),
                left: item_style.margin.left.resolve_or_zero(basis),
            };
            let (align, align_safe) =
                self_alignment(&item_style.grid.align_self, &grid_style.align_items);
            let vertical_auto = (
                item_style.margin.top == Dimension::Auto,
                item_style.margin.bottom == Dimension::Auto,
            );
            let replaced = matches!(item.contents, BlockContents::Replaced(_));
            let stretch_height = item_style.height == Dimension::Auto
                && vertical_auto == (false, false)
                && (align == SelfAlign::Stretch || (align == SelfAlign::Normal && !replaced));
            let sizing = sizings[index];
            let result = results[index].take().expect("each item is placed once");
            let depends_on_height = matches!(
                item_style.height,
                Dimension::Percent(_) | Dimension::Calc { .. } | Dimension::Expr(_)
            ) || matches!(
                item_style.min_height,
                Dimension::Percent(_) | Dimension::Calc { .. } | Dimension::Expr(_)
            ) || matches!(
                item_style.max_height,
                Dimension::Percent(_) | Dimension::Calc { .. } | Dimension::Expr(_)
            ) || replaced;
            let target_height = stretch_height.then(|| {
                (area_height - margin.vertical() - item_style.outer_edges(basis).vertical())
                    .max(0.0)
            });
            let current_content =
                result.fragment.rect.height - item_style.outer_edges(basis).vertical();
            let relayout = depends_on_height
                || target_height.is_some_and(|target| (target - current_content).abs() > 0.01);
            let result = if relayout {
                self.layout_grid_item(
                    item,
                    area_width,
                    Some(area_height),
                    sizing.width,
                    target_height,
                )
            } else {
                // Keep the result laid out for row sizing.
                result
            };
            let size = result.fragment.rect;
            let free_x = area_width - size.width - margin.horizontal();
            let free_y = area_height - size.height - margin.vertical();
            let offset_x = align_offset(
                free_x,
                sizing.justify,
                sizing.justify_safe,
                sizing.auto_margins,
            );
            let offset_y = align_offset(free_y, align, align_safe, vertical_auto);
            let mut result = result;
            result.fragment.margin = margin;
            let (mut fragment, nested) =
                result.place(x + offset_x + margin.left, y + offset_y + margin.top);
            if fragment.placement == Placement::Float {
                fragment.placement = Placement::InFlow;
            }
            placed.push(fragment);
            absolutes.extend(nested);
        }
        children.extend(placed);

        // Absolutely positioned children: a positioned container is their
        // containing block, narrowed to their grid area.
        let container_height = inner_height;
        for block in absolute {
            let pending = PendingAbsolute {
                block: block.clone(),
                x: 0.0,
                y: 0.0,
            };
            if !style.contains_absolute() || block.style.position == Position::Fixed {
                absolutes.push(pending);
                continue;
            }
            let own = &block.style.grid;
            let axis = |lines: &Lines,
                        origin: i32,
                        start: &GridLine,
                        end: &GridLine,
                        positions: &[f32],
                        tracks: &[Track],
                        before: f32,
                        size: f32,
                        after: f32| {
                let count = tracks.len() as i32;
                let line_at = |line: Option<i32>, is_start: bool| {
                    let line = line? - origin;
                    if !(0..=count).contains(&line) {
                        return None;
                    }
                    let line = line as usize;
                    Some(if is_start {
                        if line < tracks.len() {
                            positions[line]
                        } else {
                            positions[line - 1] + tracks[line - 1].base
                        }
                    } else if line == 0 {
                        positions[0]
                    } else {
                        positions[line - 1] + tracks[line - 1].base
                    })
                };
                // `auto` lines, and spans against them, are the padding
                // edges; a span against a definite line counts from it.
                let definite =
                    |line: &GridLine| !matches!(line, GridLine::Auto | GridLine::Span { .. });
                let is_span = |line: &GridLine| matches!(line, GridLine::Span { .. });
                let (start_line, end_line) = match lines.resolve(start, end) {
                    Ok((a, b)) => (
                        (definite(start) || (is_span(start) && definite(end))).then_some(a),
                        (definite(end) || (is_span(end) && definite(start))).then_some(b),
                    ),
                    Err(_) => (None, None),
                };
                let first = if tracks.is_empty() {
                    None
                } else {
                    line_at(start_line, true)
                }
                .unwrap_or(-before);
                let last = if tracks.is_empty() {
                    None
                } else {
                    line_at(end_line, false)
                }
                .unwrap_or(size + after);
                (first, (last - first).max(0.0))
            };
            let (cb_x, cb_width) = axis(
                &grid.column_lines,
                grid.column_origin,
                &own.column_start,
                &own.column_end,
                &column_positions,
                &grid.columns,
                padding.left,
                width,
                padding.right,
            );
            let (cb_y, cb_height) = axis(
                &grid.row_lines,
                grid.row_origin,
                &own.row_start,
                &own.row_end,
                &row_positions,
                &grid.rows,
                padding.top,
                container_height,
                padding.bottom,
            );
            let cb = Rect {
                x: cb_x,
                y: cb_y,
                width: cb_width,
                height: cb_height,
            };
            let remaining = self.place_absolutes(vec![pending], cb, false, children);
            absolutes.extend(remaining);
        }
        FlowResult {
            height: if height.is_some() {
                inner_height
            } else {
                rows_used
            },
            margin_top: CollapsibleMargin::default(),
            margin_bottom: CollapsibleMargin::default(),
            has_content: !grid.items.is_empty(),
            absolutes,
        }
    }

    /// How an item is sized and aligned in the inline axis of an area
    /// `area_width` wide (§10.3, CSS Box Alignment 3 §6.1).
    fn item_sizing(
        &self,
        item: &BlockBox,
        container: &ComputedStyle,
        area_width: f32,
    ) -> ItemSizing {
        let style = &item.style;
        let (justify, justify_safe) =
            self_alignment(&style.grid.justify_self, &container.grid.justify_items);
        let auto_margins = (
            style.margin.left == Dimension::Auto,
            style.margin.right == Dimension::Auto,
        );
        let replaced = matches!(item.contents, BlockContents::Replaced(_));
        let stretch = auto_margins == (false, false)
            && (justify == SelfAlign::Stretch || (justify == SelfAlign::Normal && !replaced));
        // A non-stretched `auto` width fits the content (§6.6, CSS Sizing 3).
        let width = (style.width == Dimension::Auto && !stretch && !replaced).then(|| {
            let basis = Some(area_width);
            let margins = style.margin.left.resolve_or_zero(basis)
                + style.margin.right.resolve_or_zero(basis);
            let edges = style.outer_edges(basis).horizontal();
            let (min_content, max_content) = self.intrinsic_content_sizes(item);
            max_content
                .min((area_width - margins - edges).max(0.0))
                .max(min_content)
        });
        ItemSizing {
            width,
            justify,
            justify_safe,
            auto_margins,
        }
    }

    /// Lays out a grid item in an area `area_width` wide (and, once rows are
    /// sized, `area_height` tall), forcing its content width and height
    /// when given.
    fn layout_grid_item(
        &self,
        source: &BlockBox,
        area_width: f32,
        area_height: Option<f32>,
        width: Option<f32>,
        height: Option<f32>,
    ) -> BlockResult {
        let cb = ContainingBlock::new(area_width, area_height);
        // A grid item establishes an independent formatting context (CSS
        // Grid 1 §6.1), so its children's margins and floats stay inside it.
        if width.is_none() && height.is_none() && source.establishes_bfc {
            return self.layout_block_level(source, cb, None);
        }
        let mut item = source.clone();
        item.establishes_bfc = true;
        if width.is_none() && height.is_none() {
            return self.layout_block_level(&item, cb, None);
        }
        let mut computed = (*item.style).clone();
        if computed.box_sizing == BoxSizing::BorderBox {
            if width.is_none()
                && let Some(content) = computed.content_width(Some(area_width))
            {
                computed.width = Dimension::Px(content);
            }
            if height.is_none()
                && let Some(content) = computed.content_height(Some(area_width), area_height)
            {
                computed.height = Dimension::Px(content);
            }
            computed.box_sizing = BoxSizing::ContentBox;
        }
        if let Some(width) = width {
            computed.width = Dimension::Px(width);
        }
        if let Some(height) = height {
            computed.height = Dimension::Px(height);
        }
        item.style = Rc::new(computed);
        self.layout_block_level(&item, cb, None)
    }
}

/// An item's inline-axis sizing and alignment.
#[derive(Debug, Clone, Copy)]
struct ItemSizing {
    /// The content width to force, for items that fit their content.
    width: Option<f32>,
    justify: SelfAlign,
    justify_safe: bool,
    auto_margins: (bool, bool),
}

/// A grid container's in-flow children, the grid items, in order-modified
/// document order (§4.1, CSS Display 3 `order`).
fn in_flow_items(list: &[BlockBox]) -> Vec<&BlockBox> {
    let mut items: Vec<&BlockBox> = list
        .iter()
        .filter(|child| !child.style.is_absolutely_positioned())
        .collect();
    items.sort_by_key(|item| item.style.order);
    items
}

/// The grid items of a grid container whose content is only inline-level:
/// each run of inline content that is not only collapsible white space is
/// wrapped in an anonymous grid item (CSS Grid 1 §6). A broken image's `alt`
/// text stands for the image element, so it is an item of its own.
pub(crate) fn anonymous_items(
    items: &[crate::box_tree::InlineItem],
    style: &Rc<ComputedStyle>,
) -> Vec<BlockBox> {
    let mut list = Vec::new();
    let mut run = Vec::new();
    for item in items {
        if let crate::box_tree::InlineItem::Text {
            node,
            element: Some(element),
            ..
        } = item
            && element == node
        {
            list.extend(anonymous_item(&std::mem::take(&mut run), style));
            list.extend(anonymous_item(std::slice::from_ref(item), style));
        } else {
            run.push(item.clone());
        }
    }
    list.extend(anonymous_item(&run, style));
    list
}

/// The anonymous grid item wrapping one run of a grid container's inline
/// content, or `None` when the run is only collapsible white space.
fn anonymous_item(
    items: &[crate::box_tree::InlineItem],
    style: &Rc<ComputedStyle>,
) -> Option<BlockBox> {
    if items.iter().all(crate::box_tree::is_collapsible_whitespace) {
        return None;
    }
    let mut anonymous = ComputedStyle::anonymous(Some(style));
    anonymous.grid_item = true;
    anonymous.flex_item = true;
    Some(BlockBox {
        node: None,
        style: Rc::new(anonymous),
        establishes_bfc: true,
        clips_contents: false,
        centers_lines: false,
        contents: BlockContents::Inlines(items.to_vec()),
        control: None,
    })
}
