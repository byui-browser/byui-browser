//! Grid layout (CSS Grid Layout 1): property parsing, item placement, and
//! track sizing.
//!
//! [`GridStyle`] holds the parsed `grid-*` and gap properties.
//! [`Context::layout_grid`] places a grid container's items in cells, sizes
//! the columns, measures the items to size the rows, and lays each item out
//! again in its grid area. [`Context::grid_intrinsic_sizes`] measures a grid
//! that shrinks to fit its contents.
//!
//! Limitations:
//! - Track lists take lengths, percentages, `fr`, `auto`, `min-content`,
//!   `max-content`, `minmax()`, and `repeat(<count>, …)`. Subgrid, masonry,
//!   named lines, `grid-template-areas`, `repeat(auto-fill | auto-fit, …)`,
//!   and `fit-content()` are not supported, and `calc()`, `min()`, `max()`,
//!   and `clamp()` are supported only when they reduce to a pure length or a
//!   pure percentage; a track list using an unsupported value is ignored.
//! - `grid-auto-flow` supports `row` and `column`; `dense` packing is not
//!   supported.
//! - Placement takes line numbers and `span <count>`; named lines and areas
//!   behave as `auto`. The `grid`, `grid-template`, and `grid-area`
//!   shorthands are not supported.
//! - `justify-items` on the container is honored: `start`/`left`,
//!   `center`, and `end`/`right` shrink `auto`-width items to fit their
//!   content and position them in their area; `normal` and `stretch` fill it.
//!   `align-content` supports centered and end offsets, while `align-items`
//!   and `align-self` support start, center, end, and stretch placement inside
//!   grid areas. Baseline alignment and full content-distribution modes are
//!   not implemented.
//! - Absolutely positioned children use the container's content-box origin
//!   as their static position and ignore the grid placement properties.

use std::collections::BTreeMap;
use std::rc::Rc;

use css::values::{LengthContext, parse_calc_expression, parse_length, parse_percentage};

use crate::block::{CollapsibleMargin, ContainingBlock, FlowResult};
use crate::box_tree::{BlockBox, BlockContents};
use crate::layout::Context;
use crate::positioned::PendingAbsolute;
use crate::style::{BoxSizing, ComputedStyle, Dimension};
use crate::tree::LayoutBox;

/// The largest line number or span honored, and the most tracks one track
/// list may name. Larger line numbers and spans are clamped, so that a huge
/// value cannot exhaust memory (CSS Grid 1 §6.4 allows this).
const MAX_TRACKS: usize = 1000;

/// Tolerance for floating-point error when sharing out space.
const EPSILON: f32 = 0.001;

/// One sizing function of a track.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Breadth {
    /// A length in CSS pixels.
    Px(f32),
    /// A percentage of the container's content box; `auto` when that size
    /// is indefinite.
    Percent(f32),
    Auto,
    MinContent,
    MaxContent,
    /// A share of the free space. Only valid as a maximum.
    Fr(f32),
}

impl Breadth {
    /// Parses one `<track-breadth>`.
    fn parse(value: &str, context: &LengthContext) -> Option<Self> {
        let value = value.trim().to_ascii_lowercase();
        match value.as_str() {
            "auto" => return Some(Self::Auto),
            "min-content" => return Some(Self::MinContent),
            "max-content" => return Some(Self::MaxContent),
            _ => {}
        }
        let valid = |amount: f32| (amount.is_finite() && amount >= 0.0).then_some(amount);
        if ["calc(", "min(", "max(", "clamp("]
            .iter()
            .any(|name| value.starts_with(name))
        {
            // Only a pure length or a pure percentage has a track size here.
            let (px, percent) = parse_calc_expression(&value, context)?.as_linear()?;
            return match (px, percent) {
                (px, 0.0) => valid(px).map(Self::Px),
                (0.0, percent) => valid(percent).map(Self::Percent),
                _ => None,
            };
        }
        if let Some(factor) = value.strip_suffix("fr") {
            return valid(factor.parse().ok()?).map(Self::Fr);
        }
        match parse_percentage(&value) {
            Some(percent) => valid(percent).map(Self::Percent),
            None => valid(parse_length(&value)?.to_px(context)).map(Self::Px),
        }
    }

    /// Replaces a percentage with its pixel size, or with `auto` when
    /// `basis` is indefinite.
    fn resolved(self, basis: Option<f32>) -> Self {
        match (self, basis) {
            (Self::Percent(percent), Some(basis)) => Self::Px(basis * percent / 100.0),
            (Self::Percent(_), None) => Self::Auto,
            (other, _) => other,
        }
    }

    /// Whether the size comes from the items in the track.
    fn is_intrinsic(self) -> bool {
        matches!(self, Self::Auto | Self::MinContent | Self::MaxContent)
    }
}

/// A track's minimum and maximum sizing functions.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct TrackSize {
    pub min: Breadth,
    pub max: Breadth,
}

impl TrackSize {
    const AUTO: Self = Self {
        min: Breadth::Auto,
        max: Breadth::Auto,
    };

    /// Parses one `<track-size>`: a breadth or `minmax()`.
    fn parse(value: &str, context: &LengthContext) -> Option<Self> {
        if let Some(arguments) = function_arguments(value, "minmax") {
            let (min, max) = arguments.split_once(',')?;
            let min = Breadth::parse(min, context)?;
            if matches!(min, Breadth::Fr(_)) {
                return None;
            }
            let max = Breadth::parse(max, context)?;
            return Some(Self { min, max });
        }
        let breadth = Breadth::parse(value, context)?;
        Some(Self {
            // A bare `<flex>` is `minmax(auto, <flex>)`.
            min: match breadth {
                Breadth::Fr(_) => Breadth::Auto,
                other => other,
            },
            max: breadth,
        })
    }
}

/// The text between the parentheses of `name(…)`.
fn function_arguments<'a>(value: &'a str, name: &str) -> Option<&'a str> {
    let head = value.get(..name.len())?;
    if !head.eq_ignore_ascii_case(name) {
        return None;
    }
    value[name.len()..].strip_prefix('(')?.strip_suffix(')')
}

/// Splits a track list at top-level white space. A function may also directly
/// follow another component, as in `10px minmax(0, 1fr)`.
fn components(value: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0_usize;
    let mut start = None;
    for (index, character) in value.char_indices() {
        if character.is_whitespace() && depth == 0 {
            if let Some(begin) = start.take() {
                parts.push(&value[begin..index]);
            }
            continue;
        }
        let begin = *start.get_or_insert(index);
        match character {
            '(' => depth += 1,
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    parts.push(&value[begin..index + 1]);
                    start = None;
                }
            }
            _ => {}
        }
    }
    if let Some(begin) = start {
        parts.push(&value[begin..]);
    }
    parts
}

/// Parses a `grid-template-*` track list. `None` means it is invalid or uses
/// an unsupported feature.
fn parse_template(value: &str, context: &LengthContext) -> Option<Vec<TrackSize>> {
    if value.eq_ignore_ascii_case("none") {
        return Some(Vec::new());
    }
    let mut tracks = Vec::new();
    for part in components(value) {
        if let Some(arguments) = function_arguments(part, "repeat") {
            let (count, list) = arguments.split_once(',')?;
            let count = count.trim().parse::<usize>().ok().filter(|n| *n > 0)?;
            let repeated = parse_tracks(list, context)?;
            let room = MAX_TRACKS.saturating_sub(tracks.len()) / repeated.len();
            for _ in 0..count.min(room) {
                tracks.extend_from_slice(&repeated);
            }
        } else {
            tracks.push(TrackSize::parse(part, context)?);
        }
    }
    tracks.truncate(MAX_TRACKS);
    (!tracks.is_empty()).then_some(tracks)
}

/// Parses one or more track sizes without `repeat()`, as `grid-auto-*` takes.
fn parse_tracks(value: &str, context: &LengthContext) -> Option<Vec<TrackSize>> {
    let tracks = components(value)
        .into_iter()
        .map(|part| TrackSize::parse(part, context))
        .collect::<Option<Vec<_>>>()?;
    (!tracks.is_empty()).then_some(tracks)
}

/// One end of an item's placement on an axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum GridLine {
    #[default]
    Auto,
    /// A line number: 1 is the first line, -1 the last explicit line.
    Number(i32),
    /// The number of tracks the item covers.
    Span(usize),
}

impl GridLine {
    /// Parses `auto`, a nonzero line number, or `span <count>`; anything
    /// else, including a named line, is `auto`.
    fn parse(value: &str) -> Self {
        let limit = MAX_TRACKS as i32;
        let parts: Vec<_> = value.split_ascii_whitespace().collect();
        let number = |part: &str| part.parse::<i32>().ok();
        let span = |count: i32| {
            if count > 0 {
                Self::Span(count.min(limit) as usize)
            } else {
                Self::Auto
            }
        };
        match *parts {
            [keyword] if keyword.eq_ignore_ascii_case("span") => Self::Auto,
            [line] => match number(line) {
                Some(line) if line != 0 => Self::Number(line.clamp(-limit, limit)),
                _ => Self::Auto,
            },
            [keyword, count] if keyword.eq_ignore_ascii_case("span") => {
                number(count).map_or(Self::Auto, span)
            }
            [count, keyword] if keyword.eq_ignore_ascii_case("span") => {
                number(count).map_or(Self::Auto, span)
            }
            _ => Self::Auto,
        }
    }
}

/// The grid container and grid item properties of an element.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct GridStyle {
    /// `grid-template-columns`; empty for `none`.
    pub columns: Vec<TrackSize>,
    /// `grid-template-rows`; empty for `none`.
    pub rows: Vec<TrackSize>,
    /// `grid-auto-columns`; never empty.
    pub auto_columns: Vec<TrackSize>,
    /// `grid-auto-rows`; never empty.
    pub auto_rows: Vec<TrackSize>,
    /// Whether `grid-auto-flow` is `column`.
    pub flow_column: bool,
    /// `column-gap`, in pixels or a percentage of the container's width.
    pub column_gap: Dimension,
    /// `row-gap`, in pixels or a percentage of the container's height.
    pub row_gap: Dimension,
    /// `grid-column-start` and `grid-column-end`.
    pub column: (GridLine, GridLine),
    /// `grid-row-start` and `grid-row-end`.
    pub row: (GridLine, GridLine),
    /// `justify-items`: how items sit in their area's width.
    pub justify_items: JustifyItems,
}

/// A grid container's `justify-items`, in a left-to-right writing mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum JustifyItems {
    /// `normal` or `stretch`: `auto`-width items fill their area.
    #[default]
    Stretch,
    /// `start` or `left`: items fit their content at the area's left edge.
    Start,
    /// `center`: items fit their content, centered in the area.
    Center,
    /// `end` or `right`: items fit their content at the area's right edge.
    End,
}

impl JustifyItems {
    /// Parses a `justify-items` value; unsupported values are `None`.
    fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "normal" | "stretch" => Self::Stretch,
            "start" | "left" | "flex-start" | "self-start" => Self::Start,
            "center" => Self::Center,
            "end" | "right" | "flex-end" | "self-end" => Self::End,
            _ => return None,
        })
    }

    /// The share of an area's free width placed before an item.
    fn offset(self, free: f32) -> f32 {
        match self {
            Self::Stretch | Self::Start => 0.0,
            Self::Center => free / 2.0,
            Self::End => free,
        }
    }
}

impl Default for GridStyle {
    fn default() -> Self {
        Self {
            columns: Vec::new(),
            rows: Vec::new(),
            auto_columns: vec![TrackSize::AUTO],
            auto_rows: vec![TrackSize::AUTO],
            flow_column: false,
            column_gap: Dimension::Px(0.0),
            row_gap: Dimension::Px(0.0),
            column: Default::default(),
            row: Default::default(),
            justify_items: JustifyItems::Stretch,
        }
    }
}

impl GridStyle {
    /// Reads the grid properties through `get`, which returns a property's
    /// computed declaration. Invalid and unsupported values leave the
    /// property at its initial value.
    pub(crate) fn from_declarations<'a>(
        get: impl Fn(&str) -> Option<&'a str>,
        context: &LengthContext,
    ) -> Self {
        let initial = Self::default();
        let template = |property: &str| {
            let value = get(property)?;
            let tracks = parse_template(value, context);
            if tracks.is_none() {
                log::debug!("ignoring unsupported {property} value {value:?}; using none");
            }
            tracks
        };
        let auto = |property: &str| get(property).and_then(|value| parse_tracks(value, context));
        let gap = |property: &str| {
            let value = get(property)?;
            match Breadth::parse(value, context)? {
                Breadth::Px(px) => Some(Dimension::Px(px)),
                Breadth::Percent(percent) => Some(Dimension::Percent(percent)),
                _ => None,
            }
        };
        let line = |property: &str| get(property).map_or(GridLine::Auto, GridLine::parse);
        Self {
            columns: template("grid-template-columns").unwrap_or(initial.columns),
            rows: template("grid-template-rows").unwrap_or(initial.rows),
            auto_columns: auto("grid-auto-columns").unwrap_or(initial.auto_columns),
            auto_rows: auto("grid-auto-rows").unwrap_or(initial.auto_rows),
            flow_column: get("grid-auto-flow")
                .is_some_and(|value| value.eq_ignore_ascii_case("column")),
            column_gap: gap("column-gap").unwrap_or(initial.column_gap),
            row_gap: gap("row-gap").unwrap_or(initial.row_gap),
            column: (line("grid-column-start"), line("grid-column-end")),
            row: (line("grid-row-start"), line("grid-row-end")),
            justify_items: get("justify-items")
                .and_then(JustifyItems::parse)
                .unwrap_or_default(),
        }
    }
}

/// A run of tracks on one axis. Track 0 is the first explicit track;
/// negative indexes are implicit tracks before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Span {
    start: i32,
    len: i32,
}

impl Span {
    fn end(self) -> i32 {
        self.start + self.len
    }

    fn overlaps(self, other: Self) -> bool {
        self.start < other.end() && other.start < self.end()
    }
}

/// Resolves an item's placement on an axis with `explicit` explicit tracks
/// (CSS Grid 1 §8.3). The start is `None` when it must be auto-placed.
fn resolve_lines((start, end): (GridLine, GridLine), explicit: usize) -> (Option<i32>, i32) {
    use GridLine::{Auto, Number, Span};
    let index = |line: i32| {
        if line > 0 {
            line - 1
        } else {
            explicit as i32 + 1 + line
        }
    };
    match (start, end) {
        (Number(a), Number(b)) => {
            let (a, b) = (index(a), index(b));
            // Lines in the wrong order swap; equal lines drop the end.
            match a.cmp(&b) {
                std::cmp::Ordering::Less => (Some(a), b - a),
                std::cmp::Ordering::Equal => (Some(a), 1),
                std::cmp::Ordering::Greater => (Some(b), a - b),
            }
        }
        (Number(a), Span(n)) => (Some(index(a)), n as i32),
        (Number(a), Auto) => (Some(index(a)), 1),
        (Span(n), Number(b)) => (Some(index(b) - n as i32), n as i32),
        (Auto, Number(b)) => (Some(index(b) - 1), 1),
        (Span(n), _) | (Auto, Span(n)) => (None, n as i32),
        (Auto, Auto) => (None, 1),
    }
}

/// Where each item goes, and the tracks the whole grid covers.
#[derive(Debug)]
struct Placements {
    /// Each item's columns and rows, in item order.
    items: Vec<(Span, Span)>,
    columns: Span,
    rows: Span,
}

/// Places items in cells, auto-placing without dense packing
/// (CSS Grid 1 §8.5).
fn place_items(style: &GridStyle, items: &[&BlockBox]) -> Placements {
    // The "major" axis is the one auto-placement advances along: rows for
    // `grid-auto-flow: row`.
    let flow_column = style.flow_column;
    let (major_count, minor_count) = if flow_column {
        (style.columns.len(), style.rows.len())
    } else {
        (style.rows.len(), style.columns.len())
    };
    let requests: Vec<_> = items
        .iter()
        .map(|item| {
            let grid = &item.style.grid;
            let (major, minor) = if flow_column {
                (grid.column, grid.row)
            } else {
                (grid.row, grid.column)
            };
            (
                resolve_lines(major, major_count),
                resolve_lines(minor, minor_count),
            )
        })
        .collect();
    let mut placed: Vec<Option<(Span, Span)>> = vec![None; items.len()];
    // The occupied minor spans of each major track.
    let mut occupied: BTreeMap<i32, Vec<Span>> = BTreeMap::new();
    fn fits(occupied: &BTreeMap<i32, Vec<Span>>, major: Span, minor: Span) -> bool {
        occupied
            .range(major.start..major.end())
            .all(|(_, spans)| !spans.iter().any(|span| span.overlaps(minor)))
    }
    fn occupy(occupied: &mut BTreeMap<i32, Vec<Span>>, major: Span, minor: Span) {
        for track in major.start..major.end() {
            occupied.entry(track).or_default().push(minor);
        }
    }
    let mut minor_min = 0;
    let mut minor_max = minor_count as i32;
    let mut major_min = 0;
    for ((major, _), (minor, minor_len)) in &requests {
        if let Some(start) = minor {
            minor_min = minor_min.min(*start);
            minor_max = minor_max.max(start + minor_len);
        }
        if let Some(start) = major {
            major_min = major_min.min(*start);
        }
    }
    for ((_, _), (minor, minor_len)) in &requests {
        if minor.is_none() {
            minor_max = minor_max.max(minor_min + minor_len);
        }
    }
    minor_max = minor_max.max(minor_min + 1);

    // Items with a definite position on both axes.
    for (request, slot) in requests.iter().zip(&mut placed) {
        if let ((Some(major), major_len), (Some(minor), minor_len)) = *request {
            let major = Span {
                start: major,
                len: major_len,
            };
            let minor = Span {
                start: minor,
                len: minor_len,
            };
            occupy(&mut occupied, major, minor);
            *slot = Some((major, minor));
        }
    }
    // Items locked to a major track, each after the ones already there.
    let mut row_cursors: BTreeMap<i32, i32> = BTreeMap::new();
    for (request, slot) in requests.iter().zip(&mut placed) {
        if let ((Some(start), major_len), (None, minor_len)) = *request {
            let major = Span {
                start,
                len: major_len,
            };
            let mut minor = Span {
                start: row_cursors.get(&start).copied().unwrap_or(minor_min),
                len: minor_len,
            };
            while !fits(&occupied, major, minor) {
                minor.start += 1;
            }
            occupy(&mut occupied, major, minor);
            row_cursors.insert(start, minor.end());
            minor_max = minor_max.max(minor.end());
            *slot = Some((major, minor));
        }
    }
    // Everything else follows the auto-placement cursor.
    let (mut cursor_major, mut cursor_minor) = (major_min, minor_min);
    for (request, slot) in requests.iter().zip(&mut placed) {
        let ((None, major_len), (minor_start, minor_len)) = *request else {
            continue;
        };
        match minor_start {
            Some(start) => {
                if start < cursor_minor {
                    cursor_major += 1;
                }
                cursor_minor = start;
            }
            None if cursor_minor + minor_len > minor_max => {
                cursor_major += 1;
                cursor_minor = minor_min;
            }
            None => {}
        }
        let (major, minor) = loop {
            let major = Span {
                start: cursor_major,
                len: major_len,
            };
            let minor = Span {
                start: cursor_minor,
                len: minor_len,
            };
            if fits(&occupied, major, minor) {
                break (major, minor);
            }
            if minor_start.is_none() && cursor_minor + minor_len < minor_max {
                cursor_minor += 1;
            } else {
                cursor_major += 1;
                cursor_minor = minor_start.unwrap_or(minor_min);
            }
        };
        occupy(&mut occupied, major, minor);
        if minor_start.is_none() {
            cursor_minor = minor.end();
        }
        *slot = Some((major, minor));
    }

    let items: Vec<_> = placed
        .into_iter()
        .flatten()
        .map(|(major, minor)| {
            if flow_column {
                (major, minor)
            } else {
                (minor, major)
            }
        })
        .collect();
    let extent = |explicit: usize, spans: &dyn Fn(&(Span, Span)) -> Span| {
        let (start, end) = items
            .iter()
            .map(spans)
            .fold((0, explicit as i32), |(start, end), span| {
                (start.min(span.start), end.max(span.end()))
            });
        Span {
            start,
            len: end - start,
        }
    };
    Placements {
        columns: extent(style.columns.len(), &|item| item.0),
        rows: extent(style.rows.len(), &|item| item.1),
        items,
    }
}

/// The sizing functions of every track in `range`: the explicit tracks, with
/// `auto` repeating outward from them on both sides (CSS Grid 1 §7.6).
fn track_sizes(explicit: &[TrackSize], auto: &[TrackSize], range: Span) -> Vec<TrackSize> {
    let count = auto.len() as i32;
    (range.start..range.end())
        .map(|index| {
            if index < 0 {
                auto[index.rem_euclid(count) as usize]
            } else {
                explicit
                    .get(index as usize)
                    .copied()
                    .unwrap_or_else(|| auto[(index as usize - explicit.len()) % auto.len()])
            }
        })
        .collect()
}

/// The space an axis's tracks are sized into.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Available {
    /// A known content-box size.
    Definite(f32),
    /// A height set by the contents, but at least `at_least`.
    Indefinite { at_least: f32 },
    /// Measuring the container's min-content size.
    MinContent,
    /// Measuring the container's max-content size.
    MaxContent,
}

/// An item's effect on the tracks it covers on one axis. Sizes include the
/// item's margins.
#[derive(Debug, Clone, Copy)]
struct Contribution {
    /// The first track covered, as an index into the sized tracks.
    start: usize,
    len: usize,
    /// The size an item with a definite preferred or minimum size needs.
    minimum: f32,
    /// Whether `minimum` is the automatic minimum size (CSS Grid 1 §6.6),
    /// which depends on the tracks covered.
    automatic: bool,
    min_content: f32,
    max_content: f32,
}

/// A track while its size is being resolved.
#[derive(Debug, Clone, Copy)]
struct Track {
    min: Breadth,
    max: Breadth,
    base: f32,
    limit: f32,
}

impl Track {
    fn flex(&self) -> Option<f32> {
        match self.max {
            Breadth::Fr(factor) => Some(factor),
            _ => None,
        }
    }
}

/// Sizes one axis's tracks (CSS Grid 1 §11.3) and returns their sizes.
fn size_tracks(
    sizes: &[TrackSize],
    items: &[Contribution],
    gap: f32,
    available: Available,
    stretch_auto: bool,
) -> Vec<f32> {
    let basis = match available {
        Available::Definite(size) => Some(size),
        _ => None,
    };
    let mut tracks: Vec<Track> = sizes
        .iter()
        .map(|size| {
            let (min, max) = (size.min.resolved(basis), size.max.resolved(basis));
            let base = match min {
                Breadth::Px(px) => px,
                _ => 0.0,
            };
            let limit = match max {
                Breadth::Px(px) => px.max(base),
                _ => f32::INFINITY,
            };
            Track {
                min,
                max,
                base,
                limit,
            }
        })
        .collect();
    let gaps = gap * tracks.len().saturating_sub(1) as f32;

    size_intrinsic_tracks(&mut tracks, items, gap, available);
    for track in &mut tracks {
        if track.limit.is_infinite() {
            track.limit = track.base;
        }
    }

    // Maximize tracks (§11.6).
    let used = |tracks: &[Track]| gaps + tracks.iter().map(|track| track.base).sum::<f32>();
    match available {
        Available::Definite(size) => maximize(&mut tracks, size - gaps),
        Available::MinContent => {}
        Available::Indefinite { .. } | Available::MaxContent => {
            for track in &mut tracks {
                track.base = track.base.max(track.limit);
            }
        }
    }

    // Expand flexible tracks (§11.7).
    let fraction = match available {
        Available::Definite(size) => flex_fraction(&tracks, size - gaps),
        Available::MinContent => 0.0,
        Available::Indefinite { .. } | Available::MaxContent => {
            let from_tracks = tracks
                .iter()
                .filter_map(|track| Some(track.base / track.flex()?.max(1.0)));
            let from_items = items.iter().filter_map(|item| {
                let spanned = &tracks[item.start..item.start + item.len];
                spanned
                    .iter()
                    .any(|track| track.flex().is_some())
                    .then(|| flex_fraction(spanned, item.max_content - gap * (item.len - 1) as f32))
            });
            from_tracks.chain(from_items).fold(0.0, f32::max)
        }
    };
    let expanded = |fraction: f32| {
        let mut tracks = tracks.clone();
        for track in &mut tracks {
            if let Some(factor) = track.flex() {
                track.base = track.base.max(fraction * factor);
            }
        }
        tracks
    };
    let mut result = expanded(fraction);
    if let Available::Indefinite { at_least } = available
        && used(&result) < at_least
    {
        result = expanded(flex_fraction(&tracks, at_least - gaps));
    }

    // Stretch `auto` tracks (§11.8), since `justify-content` and
    // `align-content` always act as `normal`.
    let target = match available {
        Available::Definite(size) => size,
        Available::Indefinite { at_least } => at_least,
        Available::MinContent | Available::MaxContent => 0.0,
    };
    let free = target - used(&result);
    let autos = result
        .iter()
        .filter(|track| track.max == Breadth::Auto)
        .count();
    if stretch_auto && free > 0.0 && autos > 0 {
        for track in &mut result {
            if track.max == Breadth::Auto {
                track.base += free / autos as f32;
            }
        }
    }
    result.into_iter().map(|track| track.base).collect()
}

/// How much room an item needs from the tracks it covers.
type Size<'s> = &'s dyn Fn(&[Track], &Contribution) -> f32;

/// One step of intrinsic sizing: the size items need, and which sizing
/// functions make a track grow to provide it.
type Phase<'s> = (Size<'s>, fn(Breadth) -> bool);

/// Sizes tracks with intrinsic sizing functions to fit their items
/// (CSS Grid 1 §11.5): first items in no flexible track, from the smallest
/// span up, then items covering flexible tracks.
fn size_intrinsic_tracks(
    tracks: &mut [Track],
    items: &[Contribution],
    gap: f32,
    available: Available,
) {
    let constrained = matches!(available, Available::MinContent | Available::MaxContent);
    let flexible = |tracks: &[Track], item: &Contribution| {
        tracks[item.start..item.start + item.len]
            .iter()
            .any(|track| track.flex().is_some())
    };
    let mut groups: BTreeMap<(bool, usize), Vec<&Contribution>> = BTreeMap::new();
    for item in items {
        let flex = flexible(tracks, item);
        let span = if flex { 0 } else { item.len };
        groups.entry((flex, span)).or_default().push(item);
    }
    for ((flex, _), group) in groups {
        let minimum = |tracks: &[Track], item: &Contribution| {
            let spanned = &tracks[item.start..item.start + item.len];
            // The most room fixed maximums leave the item.
            let fixed_room = spanned
                .iter()
                .map(|track| match track.max {
                    Breadth::Px(px) => px,
                    _ => f32::INFINITY,
                })
                .sum::<f32>()
                + gap * (item.len - 1) as f32;
            if constrained {
                item.min_content.min(fixed_room).max(item.minimum)
            } else if !item.automatic
                || !spanned.iter().any(|track| track.min == Breadth::Auto)
                || (flex && item.len > 1)
            {
                item.minimum
            } else {
                item.min_content.min(fixed_room).max(item.minimum)
            }
        };
        let min_content: Size = &|_, item| item.min_content;
        let max_content: Size = &|_, item| item.max_content;
        let base_phases: [Phase; 3] = [
            (&minimum, Breadth::is_intrinsic),
            (min_content, |min| {
                matches!(min, Breadth::MinContent | Breadth::MaxContent)
            }),
            (max_content, |min| min == Breadth::MaxContent),
        ];
        for (size, affects) in base_phases {
            let mut planned = vec![0.0_f32; tracks.len()];
            for item in &group {
                let wanted = size(tracks, item) - gap * (item.len - 1) as f32;
                grow_bases(tracks, item, wanted, flex, affects, &mut planned);
            }
            for (track, increase) in tracks.iter_mut().zip(planned) {
                track.base += increase;
                track.limit = track.limit.max(track.base);
            }
        }
        // Flexible tracks have no intrinsic maximum.
        if flex {
            continue;
        }
        let limit_phases: [Phase; 2] = [
            (min_content, Breadth::is_intrinsic),
            (max_content, |max| {
                matches!(max, Breadth::Auto | Breadth::MaxContent)
            }),
        ];
        for (size, affects) in limit_phases {
            let mut planned = vec![None::<f32>; tracks.len()];
            for item in &group {
                let range = item.start..item.start + item.len;
                let current = |track: &Track| {
                    if track.limit.is_finite() {
                        track.limit
                    } else {
                        track.base
                    }
                };
                let held: f32 = tracks[range.clone()].iter().map(current).sum();
                let space = (size(tracks, item) - gap * (item.len - 1) as f32 - held).max(0.0);
                let affected: Vec<_> = range.filter(|index| affects(tracks[*index].max)).collect();
                for index in &affected {
                    let grown = current(&tracks[*index]) + space / affected.len() as f32;
                    planned[*index] = Some(planned[*index].unwrap_or(0.0).max(grown));
                }
            }
            for (track, limit) in tracks.iter_mut().zip(planned) {
                if let Some(limit) = limit {
                    track.limit = limit;
                }
            }
        }
    }
}

/// Records in `planned` how much the base sizes of the tracks `item` covers
/// must grow to total `wanted` (CSS Grid 1 §11.5.1). Only tracks whose
/// minimum `affects` accepts grow: equally, up to their limits and then past
/// them. In flexible tracks (`flex`) growth follows the flex factors.
fn grow_bases(
    tracks: &[Track],
    item: &Contribution,
    wanted: f32,
    flex: bool,
    affects: fn(Breadth) -> bool,
    planned: &mut [f32],
) {
    let range = item.start..item.start + item.len;
    let held: f32 = tracks[range.clone()].iter().map(|track| track.base).sum();
    let mut space = wanted - held;
    let affected: Vec<usize> = range
        .filter(|index| affects(tracks[*index].min))
        .filter(|index| !flex || tracks[*index].flex().is_some())
        .collect();
    if space <= 0.0 || affected.is_empty() {
        return;
    }
    let mut increase = vec![0.0_f32; tracks.len()];
    if flex {
        let factor = |index: usize| tracks[index].flex().unwrap_or(0.0);
        let total: f32 = affected.iter().map(|index| factor(*index)).sum();
        for index in &affected {
            increase[*index] = if total > 0.0 {
                space * factor(*index) / total
            } else {
                space / affected.len() as f32
            };
        }
    } else {
        let mut growing = affected.clone();
        while space > EPSILON && !growing.is_empty() {
            let share = space / growing.len() as f32;
            for index in &growing {
                let room = tracks[*index].limit - tracks[*index].base - increase[*index];
                let step = share.min(room.max(0.0));
                increase[*index] += step;
                space -= step;
            }
            growing.retain(|index| {
                tracks[*index].limit - tracks[*index].base - increase[*index] > EPSILON
            });
        }
        if space > EPSILON {
            let intrinsic: Vec<usize> = affected
                .iter()
                .copied()
                .filter(|index| tracks[*index].max.is_intrinsic())
                .collect();
            let beyond = if intrinsic.is_empty() {
                &affected
            } else {
                &intrinsic
            };
            for index in beyond {
                increase[*index] += space / beyond.len() as f32;
            }
        }
    }
    for index in affected {
        planned[index] = planned[index].max(increase[index]);
    }
}

/// Grows tracks equally toward their limits until they fill `space`.
fn maximize(tracks: &mut [Track], space: f32) {
    let mut free = space - tracks.iter().map(|track| track.base).sum::<f32>();
    loop {
        let growing = tracks
            .iter()
            .filter(|track| track.limit - track.base > EPSILON)
            .count();
        if growing == 0 || free <= EPSILON {
            return;
        }
        let share = free / growing as f32;
        for track in tracks.iter_mut() {
            let room = track.limit - track.base;
            if room > EPSILON {
                let step = share.min(room);
                track.base += step;
                free -= step;
            }
        }
    }
}

/// The size of one `fr` that makes `tracks` fill `space`
/// (CSS Grid 1 §11.7.1). A flexible track whose base size is larger than its
/// share keeps the base size.
fn flex_fraction(tracks: &[Track], space: f32) -> f32 {
    let mut inflexible = vec![false; tracks.len()];
    loop {
        let mut leftover = space;
        let mut factors = 0.0;
        for (track, inflexible) in tracks.iter().zip(&inflexible) {
            match track.flex() {
                Some(factor) if !inflexible => factors += factor,
                _ => leftover -= track.base,
            }
        }
        let fraction = leftover.max(0.0) / f32::max(factors, 1.0);
        let mut changed = false;
        for (track, inflexible) in tracks.iter().zip(&mut inflexible) {
            if let Some(factor) = track.flex()
                && !*inflexible
                && track.base > fraction * factor + EPSILON
            {
                *inflexible = true;
                changed = true;
            }
        }
        if !changed {
            return fraction;
        }
    }
}

/// The start offset and size of the area covering tracks
/// `start..start + len`.
fn area(sizes: &[f32], gap: f32, start: usize, len: usize) -> (f32, f32) {
    let offset = sizes[..start].iter().sum::<f32>() + gap * start as f32;
    let size = sizes[start..start + len].iter().sum::<f32>() + gap * (len - 1) as f32;
    (offset, size)
}

/// The size of all tracks and the gaps between them.
fn total(sizes: &[f32], gap: f32) -> f32 {
    sizes.iter().sum::<f32>() + gap * sizes.len().saturating_sub(1) as f32
}

/// Returns the offset for the supported `align-content` values.
fn grid_content_offset(value: &str, height: Option<f32>, rows: &[f32], gap: f32) -> f32 {
    let Some(height) = height else { return 0.0 };
    let free = height - total(rows, gap);
    match value {
        "center" | "safe center" | "unsafe center" => free / 2.0,
        "flex-end" | "end" | "safe flex-end" | "safe end" | "unsafe flex-end" | "unsafe end" => {
            free
        }
        value if value.starts_with("safe ") => free.max(0.0),
        _ => 0.0,
    }
}

/// Returns the offset for the supported per-item cross-axis alignment values.
fn grid_item_offset(value: &str, free: f32) -> f32 {
    let offset = match value {
        "center" | "safe center" | "unsafe center" => free / 2.0,
        "flex-end" | "end" | "safe flex-end" | "safe end" | "unsafe flex-end" | "unsafe end" => {
            free
        }
        _ => 0.0,
    };
    if value.starts_with("safe ") {
        offset.max(0.0)
    } else {
        offset
    }
}

/// An item's tracks on an axis as indexes into the sized tracks, which start
/// at `tracks.start`.
fn indexes(span: Span, tracks: Span) -> (usize, usize) {
    ((span.start - tracks.start) as usize, span.len as usize)
}

/// The in-flow items of a grid container.
fn in_flow(list: &[BlockBox]) -> Vec<&BlockBox> {
    list.iter()
        .filter(|item| !item.style.is_absolutely_positioned())
        .collect()
}

impl Context<'_> {
    /// Lays out a grid container's children in a content box `width` wide
    /// and, when definite, `height` tall. A grid of indefinite height is at
    /// least `min_height` tall. Fragments are pushed relative to the
    /// content-box origin. `margins` are the container's own vertical
    /// margins, which never collapse with its items'.
    pub(crate) fn layout_grid(
        &self,
        list: &[BlockBox],
        (width, height): (f32, Option<f32>),
        min_height: f32,
        style: &ComputedStyle,
        margins: (CollapsibleMargin, CollapsibleMargin),
        children: &mut Vec<LayoutBox>,
    ) -> FlowResult {
        let mut absolutes: Vec<_> = list
            .iter()
            .filter(|item| item.style.is_absolutely_positioned())
            .map(|block| PendingAbsolute {
                block: block.clone(),
                x: 0.0,
                y: 0.0,
            })
            .collect();
        let items = in_flow(list);
        let grid = &style.grid;
        let placements = place_items(grid, &items);

        let column_gap = grid.column_gap.resolve_or_zero(Some(width));
        let columns = size_tracks(
            &track_sizes(&grid.columns, &grid.auto_columns, placements.columns),
            &self.column_contributions(&items, &placements),
            column_gap,
            Available::Definite(width),
            true,
        );

        let row_gap = grid.row_gap.resolve_or_zero(height);
        let shrink = grid.justify_items != JustifyItems::Stretch;
        let areas: Vec<_> = placements
            .items
            .iter()
            .map(|(column, _)| {
                let (start, len) = indexes(*column, placements.columns);
                area(&columns, column_gap, start, len)
            })
            .collect();
        let contributions: Vec<_> = items
            .iter()
            .zip(&placements.items)
            .zip(&areas)
            .map(|((item, (_, row)), (_, area_width))| {
                let (start, len) = indexes(*row, placements.rows);
                self.row_contribution(item, *area_width, (start, len), shrink)
            })
            .collect();
        let stretch_rows = matches!(style.flex_align_content.as_str(), "normal" | "stretch");
        let rows = size_tracks(
            &track_sizes(&grid.rows, &grid.auto_rows, placements.rows),
            &contributions,
            row_gap,
            height.map_or(
                Available::Indefinite {
                    at_least: min_height,
                },
                Available::Definite,
            ),
            stretch_rows,
        );
        log::trace!("grid columns {columns:?}, rows {rows:?}");

        let row_offset =
            grid_content_offset(style.flex_align_content.as_str(), height, &rows, row_gap);
        for ((item, (_, row)), (x, area_width)) in items.iter().zip(&placements.items).zip(areas) {
            let (start, len) = indexes(*row, placements.rows);
            let (y, area_height) = area(&rows, row_gap, start, len);
            // Anonymous inline wrappers already position their inline content
            // inside their own line box. Applying a second grid-area offset
            // would double-count that internal vertical geometry.
            let alignment = if item.node.is_none() {
                "start"
            } else if item.style.flex_align_self != "auto" {
                item.style.flex_align_self.as_str()
            } else {
                style.flex_align_items.as_str()
            };
            let stretch = matches!(alignment, "normal" | "stretch")
                && item.style.height == Dimension::Auto
                && item.style.margin.top != Dimension::Auto
                && item.style.margin.bottom != Dimension::Auto;
            let result = self.layout_block_level(
                &self.fitted(item, area_width, stretch.then_some(area_height), shrink),
                ContainingBlock::new(area_width, Some(area_height)),
                None,
            );
            let margin = result.fragment.margin;
            let free = area_height - result.fragment.rect.height - margin.vertical();
            // `auto` vertical margins absorb the free space (§10.2).
            let top = match (item.style.margin.top, item.style.margin.bottom) {
                (Dimension::Auto, Dimension::Auto) => free.max(0.0) / 2.0,
                (Dimension::Auto, _) => free.max(0.0),
                _ => margin.top + grid_item_offset(alignment, free),
            };
            // `auto` horizontal margins already center the item.
            let left = if item.style.margin.left == Dimension::Auto
                || item.style.margin.right == Dimension::Auto
            {
                0.0
            } else {
                // Block layout gives the used right margin the leftover
                // width, so measure against the specified one.
                let right = item.style.margin.right.resolve_or_zero(Some(area_width));
                let free = area_width - result.fragment.rect.width - margin.left - right;
                // An oversized item stays at the area's start.
                grid.justify_items.offset(free.max(0.0))
            };
            let (mut fragment, nested) = result.place(x + margin.left + left, row_offset + y + top);
            fragment.margin.top = top;
            children.push(fragment);
            absolutes.extend(nested);
        }
        FlowResult {
            height: total(&rows, row_gap),
            margin_top: margins.0,
            margin_bottom: margins.1,
            has_content: !items.is_empty(),
            absolutes,
        }
    }

    /// The min-content and max-content widths of a grid container's content
    /// box. Percentage tracks count as `auto` and percentage gaps as zero.
    pub(crate) fn grid_intrinsic_sizes(
        &self,
        list: &[BlockBox],
        style: &ComputedStyle,
    ) -> (f32, f32) {
        let items = in_flow(list);
        let grid = &style.grid;
        let placements = place_items(grid, &items);
        let sizes = track_sizes(&grid.columns, &grid.auto_columns, placements.columns);
        let contributions = self.column_contributions(&items, &placements);
        let gap = grid.column_gap.resolve_or_zero(None);
        let size = |available| {
            total(
                &size_tracks(&sizes, &contributions, gap, available, true),
                gap,
            )
        };
        let min = size(Available::MinContent);
        (min, size(Available::MaxContent).max(min))
    }

    /// The items' contributions to the column sizes.
    fn column_contributions(
        &self,
        items: &[&BlockBox],
        placements: &Placements,
    ) -> Vec<Contribution> {
        items
            .iter()
            .zip(&placements.items)
            .map(|(item, (column, _))| {
                let (start, len) = indexes(*column, placements.columns);
                let style = &item.style;
                let fixed = |margin: Dimension| absolute_length(margin).unwrap_or(0.0);
                let outer = style.outer_edges(None).horizontal()
                    + fixed(style.margin.left)
                    + fixed(style.margin.right);
                let least = style
                    .content_width_for(style.min_width, None)
                    .unwrap_or(0.0)
                    + outer;
                let most = style
                    .content_width_for(style.max_width, None)
                    .map_or(f32::INFINITY, |max| max + outer);
                let (min, max) = self.intrinsic_outer_sizes(item);
                let min_content = min.min(most).max(least);
                // A definite width is the minimum whatever the content is.
                let definite = absolute_length(style.width).is_some();
                let automatic = !definite && style.min_width_auto && !style.clip_x;
                Contribution {
                    start,
                    len,
                    minimum: if definite { min_content } else { least },
                    automatic,
                    min_content,
                    max_content: max.min(most).max(least),
                }
            })
            .collect()
    }

    /// An item's contribution to the sizes of `len` rows from `start`: the
    /// height it takes in an area `area_width` wide. `shrink` is as for
    /// [`Self::fitted`].
    fn row_contribution(
        &self,
        item: &BlockBox,
        area_width: f32,
        (start, len): (usize, usize),
        shrink: bool,
    ) -> Contribution {
        let result = self.layout_block_level(
            &self.fitted(item, area_width, None, shrink),
            ContainingBlock::new(area_width, None),
            None,
        );
        let margin = result.fragment.margin.vertical();
        let size = (result.fragment.rect.height + margin).max(0.0);
        let style = &item.style;
        let basis = Some(area_width);
        let least = style
            .content_height_for(style.min_height, basis, None)
            .unwrap_or(0.0)
            + style.outer_edges(basis).vertical()
            + margin;
        let definite = absolute_length(style.height).is_some();
        Contribution {
            start,
            len,
            minimum: if definite { size } else { least.min(size) },
            automatic: !definite && style.min_height_auto && !style.clip_y,
            min_content: size,
            max_content: size,
        }
    }

    /// `item` with its `auto` sizes set to fill its grid area: the width,
    /// and the height when `height` is known. `auto` margins make the size
    /// fit the content instead, and replaced elements keep their own size
    /// (CSS Grid 1 §6.2).
    ///
    /// With `shrink`, from a `justify-items` other than `normal`/`stretch`,
    /// an `auto` width fits the content instead of filling the area.
    fn fitted(&self, item: &BlockBox, width: f32, height: Option<f32>, shrink: bool) -> BlockBox {
        let mut item = item.clone();
        if matches!(item.contents, BlockContents::Replaced(_)) {
            return item;
        }
        let basis = Some(width);
        let mut style = (*item.style).clone();
        let edges = style.outer_edges(basis);
        let margin = style.margin.map(|side| side.resolve_or_zero(basis));
        let auto = |side: Dimension| side == Dimension::Auto;
        // `fill` is a content size; the property wants the box that
        // `box-sizing` selects.
        let border_box = style.box_sizing == BoxSizing::BorderBox;
        let specified =
            |fill: f32, edges: f32| Dimension::Px(if border_box { fill + edges } else { fill });
        // A percentage that resolves is not `auto`; intrinsic keywords are
        // left for block layout.
        if style.width == Dimension::Auto {
            let fill = (width - edges.horizontal() - margin.left - margin.right).max(0.0);
            let used = if shrink || auto(style.margin.left) || auto(style.margin.right) {
                let (min, max) = self.intrinsic_content_sizes(&item);
                max.min(fill.max(min))
            } else {
                fill
            };
            style.width = specified(used, edges.horizontal());
        }
        if let Some(height) = height
            && style.height == Dimension::Auto
            && !auto(style.margin.top)
            && !auto(style.margin.bottom)
        {
            let fill = (height - edges.vertical() - margin.top - margin.bottom).max(0.0);
            style.height = specified(fill, edges.vertical());
        }
        item.style = Rc::new(style);
        item
    }
}

/// The length `dimension` names without needing a percentage basis: a plain
/// length, or a `calc()` with no percentage part. An item's contributions are
/// measured before its grid area is known, so a percentage, a `calc()` with a
/// percentage, and `min()`/`max()`/`clamp()` of a percentage are indefinite
/// there and act as `auto` (CSS Grid 1 §11.5).
fn absolute_length(dimension: Dimension) -> Option<f32> {
    match dimension {
        Dimension::Px(px) => Some(px),
        Dimension::Calc { px, percent: 0.0 } => Some(px),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONTEXT: LengthContext = LengthContext {
        font_size: 16.0,
        root_font_size: 16.0,
        viewport_width: 800.0,
        viewport_height: 600.0,
    };

    fn fixed(px: f32) -> TrackSize {
        TrackSize {
            min: Breadth::Px(px),
            max: Breadth::Px(px),
        }
    }

    #[test]
    fn track_lists_parse_every_supported_form() {
        let parse = |value| parse_template(value, &CONTEXT);
        assert_eq!(parse("none"), Some(vec![]));
        assert_eq!(parse("10px 2em"), Some(vec![fixed(10.0), fixed(32.0)]));
        assert_eq!(
            parse("REPEAT(2, 10px 25%) auto"),
            Some(vec![
                fixed(10.0),
                TrackSize {
                    min: Breadth::Percent(25.0),
                    max: Breadth::Percent(25.0)
                },
                fixed(10.0),
                TrackSize {
                    min: Breadth::Percent(25.0),
                    max: Breadth::Percent(25.0)
                },
                TrackSize::AUTO,
            ])
        );
        assert_eq!(
            parse("minmax(min-content, 1.5fr) 2fr"),
            Some(vec![
                TrackSize {
                    min: Breadth::MinContent,
                    max: Breadth::Fr(1.5)
                },
                TrackSize {
                    min: Breadth::Auto,
                    max: Breadth::Fr(2.0)
                },
            ])
        );
    }

    #[test]
    fn unsupported_and_invalid_track_lists_are_rejected() {
        for value in [
            "",
            "-1px",
            "-1fr",
            "5",
            "minmax(1fr, 10px)",
            "minmax(10px)",
            "repeat(0, 1fr)",
            "repeat(2, )",
            "repeat(auto-fill, 100px)",
            "repeat(auto-fit, minmax(100px, 1fr))",
            "repeat(2, repeat(2, 1fr))",
            "[start] 1fr [end]",
            "subgrid",
            "masonry",
            "fit-content(10px)",
        ] {
            assert_eq!(parse_template(value, &CONTEXT), None, "{value:?}");
        }
    }

    #[test]
    fn huge_repeat_counts_are_limited() {
        let tracks = parse_template("repeat(4000000000, 1px 2px)", &CONTEXT).unwrap();
        assert_eq!(tracks.len(), MAX_TRACKS);
    }

    #[test]
    fn lines_resolve_to_tracks() {
        use GridLine::{Auto, Number, Span};
        let resolve = |start, end| resolve_lines((start, end), 3);
        assert_eq!(resolve(Number(1), Number(3)), (Some(0), 2));
        assert_eq!(resolve(Number(3), Number(1)), (Some(0), 2));
        assert_eq!(resolve(Number(2), Number(2)), (Some(1), 1));
        assert_eq!(resolve(Number(1), Number(-1)), (Some(0), 3));
        assert_eq!(resolve(Number(2), Span(2)), (Some(1), 2));
        assert_eq!(resolve(Span(2), Number(-1)), (Some(1), 2));
        assert_eq!(resolve(Auto, Number(1)), (Some(-1), 1));
        assert_eq!(resolve(Span(2), Span(3)), (None, 2));
        assert_eq!(GridLine::parse("span 2"), Span(2));
        assert_eq!(GridLine::parse("0"), Auto);
        assert_eq!(GridLine::parse("sidebar"), Auto);
    }

    #[test]
    fn implicit_tracks_repeat_outward() {
        let auto = [fixed(1.0), fixed(2.0)];
        let range = Span { start: -3, len: 7 };
        assert_eq!(
            track_sizes(&[fixed(9.0)], &auto, range),
            [2.0, 1.0, 2.0, 9.0, 1.0, 2.0, 1.0].map(fixed)
        );
    }
}
