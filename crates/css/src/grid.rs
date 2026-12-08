//! CSS Grid Layout 1 value syntax: track lists, track sizes, named areas,
//! line-based placement, and `grid-auto-flow`.
//!
//! The parsers here are shared by parse-time validation (a declaration is
//! valid exactly when its value parses) and by layout, which turns the parsed
//! values into used track sizes. Lengths stay unresolved
//! ([`LengthPercentage`]) because relative units depend on the element.
//!
//! The grid shorthands (`grid-template`, `grid`, `grid-row`, `grid-column`,
//! `grid-area`, `gap`, and the `place-*` alignment shorthands) are expanded by
//! [`expand_shorthand`], which [`crate::shorthands::expand`] calls.
//!
//! Limitations: `subgrid` (CSS Grid 2) and `masonry` (CSS Grid 3) track
//! lists are rejected as invalid, so an earlier declaration applies instead,
//! as in an engine without those features.

use crate::Declaration;
use crate::values::{Length, parse_length, parse_number, parse_percentage};

/// A `<length-percentage>` in a track size, unresolved until layout.
#[derive(Debug, Clone, PartialEq)]
pub enum LengthPercentage {
    /// A non-negative length such as `10px` or `2em`.
    Length(Length),
    /// A non-negative percentage of the grid container's content box size
    /// in the track's axis, such as `25%` (stored as `25.0`).
    Percent(f32),
    /// A `calc()`, `min()`, `max()`, or `clamp()` expression, as written
    /// (lowercased). Layout resolves it with
    /// [`crate::values::parse_calc_expression`].
    Calc(String),
}

/// A `<track-breadth>`: one sizing function of a track (CSS Grid 1 §7.2.1).
#[derive(Debug, Clone, PartialEq)]
pub enum TrackBreadth {
    /// A fixed length or percentage.
    Fixed(LengthPercentage),
    /// A flexible `<flex>` length such as `1fr`; the number of `fr` units.
    /// Never negative.
    Flex(f32),
    /// `min-content`: the largest min-content contribution of the items.
    MinContent,
    /// `max-content`: the largest max-content contribution of the items.
    MaxContent,
    /// `auto`: as a minimum, the items' minimum contributions; as a maximum,
    /// `max-content`.
    Auto,
}

impl TrackBreadth {
    /// Whether this is a fixed length or percentage.
    pub fn is_fixed(&self) -> bool {
        matches!(self, Self::Fixed(_))
    }
}

/// A `<track-size>`: a track's minimum and maximum sizing functions.
#[derive(Debug, Clone, PartialEq)]
pub enum TrackSize {
    /// A single breadth used as both minimum and maximum, except that a
    /// flexible breadth `Nfr` means `minmax(auto, Nfr)`.
    Breadth(TrackBreadth),
    /// `minmax(min, max)`. The minimum is never flexible.
    MinMax(TrackBreadth, TrackBreadth),
    /// `fit-content(limit)`: `minmax(auto, max-content)` clamped to `limit`.
    FitContent(LengthPercentage),
}

impl TrackSize {
    /// Whether the size is a `<fixed-size>` (CSS Grid 1 §7.2.3): one of its
    /// sizing functions is a fixed length or percentage and the other is not
    /// flexible as a minimum. Only fixed sizes may repeat automatically.
    pub fn is_fixed(&self) -> bool {
        match self {
            Self::Breadth(breadth) => breadth.is_fixed(),
            Self::MinMax(min, max) => min.is_fixed() || max.is_fixed(),
            Self::FitContent(_) => false,
        }
    }
}

/// How many times a `repeat()` repeats its tracks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepeatCount {
    /// A positive integer.
    Count(u32),
    /// `auto-fill`: as many repetitions as fit the container.
    AutoFill,
    /// `auto-fit`: like `auto-fill`, but repetitions that end up with no
    /// items collapse to zero size.
    AutoFit,
}

/// One component of a track list, in source order.
#[derive(Debug, Clone, PartialEq)]
pub enum TrackListItem {
    /// A `[name ...]` group naming the grid line at this position.
    Names(Vec<String>),
    /// A single track.
    Size(TrackSize),
    /// `repeat(count, ...)`; `items` holds only [`TrackListItem::Names`]
    /// and [`TrackListItem::Size`].
    Repeat(RepeatCount, Vec<TrackListItem>),
}

/// A parsed `grid-template-rows` or `grid-template-columns` value. `none`
/// is the empty list.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TrackList {
    /// The list's components in source order.
    pub items: Vec<TrackListItem>,
}

/// One named area from `grid-template-areas`, as zero-based grid line
/// indices into the explicit grid (`row_start < row_end`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedArea {
    /// The area's name (case-sensitive).
    pub name: String,
    /// The first row line, counted from zero.
    pub row_start: usize,
    /// The row line after the area's last row.
    pub row_end: usize,
    /// The first column line, counted from zero.
    pub column_start: usize,
    /// The column line after the area's last column.
    pub column_end: usize,
}

/// A parsed `grid-template-areas` value other than `none`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GridAreas {
    /// The number of rows: one per string.
    pub rows: usize,
    /// The number of columns: the cells in each string.
    pub columns: usize,
    /// The named areas, in order of first appearance.
    pub areas: Vec<NamedArea>,
}

/// A `<grid-line>` placement value (CSS Grid 1 §8.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GridLine {
    /// `auto`: automatic placement or a span of one.
    Auto,
    /// A bare `<custom-ident>`: a named area's implicit line or a named line.
    Ident(String),
    /// `<integer> <custom-ident>?`: the `index`th line (negative counts from
    /// the end), or the `index`th line with that name. Never zero.
    Line {
        /// The line number, never zero.
        index: i32,
        /// The line name to count, if any.
        name: Option<String>,
    },
    /// `span <integer>? <custom-ident>?`: a span of `count` tracks, or up to
    /// the `count`th line with that name. `count` is at least 1.
    Span {
        /// The number of tracks or named lines spanned, at least 1.
        count: u32,
        /// The line name to count, if any.
        name: Option<String>,
    },
}

/// A parsed `grid-auto-flow` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AutoFlow {
    /// `column`: auto-placement fills columns before adding them.
    pub column: bool,
    /// `dense`: auto-placement backfills earlier holes.
    pub dense: bool,
}

/// A top-level piece of a grid value.
#[derive(Debug, Clone, PartialEq)]
enum Component {
    /// `[a b]`.
    Names(Vec<String>),
    /// A quoted string (unquoted, unescaped).
    String(String),
    /// `/`.
    Slash,
    /// Any other space-separated piece, functions included.
    Word(String),
}

/// Splits `value` into components, keeping function arguments together.
/// `None` for unbalanced brackets, parentheses, or quotes.
fn components(value: &str) -> Option<Vec<Component>> {
    let mut out = Vec::new();
    let mut chars = value.char_indices().peekable();
    while let Some(&(start, character)) = chars.peek() {
        match character {
            c if c.is_whitespace() => {
                chars.next();
            }
            '/' => {
                chars.next();
                out.push(Component::Slash);
            }
            '[' => {
                chars.next();
                let mut text = String::new();
                loop {
                    let (_, c) = chars.next()?;
                    if c == ']' {
                        break;
                    }
                    text.push(c);
                }
                let names: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
                if !names
                    .iter()
                    .all(|name| is_custom_ident(name) && name != "span")
                {
                    return None;
                }
                out.push(Component::Names(names));
            }
            '"' | '\'' => {
                chars.next();
                let mut text = String::new();
                loop {
                    let (_, c) = chars.next()?;
                    match c {
                        _ if c == character => break,
                        '\\' => text.push(chars.next()?.1),
                        _ => text.push(c),
                    }
                }
                out.push(Component::String(text));
            }
            _ => {
                let mut depth = 0_usize;
                let mut end = value.len();
                while let Some(&(index, c)) = chars.peek() {
                    match c {
                        '(' => depth += 1,
                        ')' => depth = depth.checked_sub(1)?,
                        _ if depth == 0
                            && (c.is_whitespace() || matches!(c, '/' | '[' | '"' | '\'')) =>
                        {
                            end = index;
                            break;
                        }
                        _ => {}
                    }
                    chars.next();
                }
                if depth != 0 {
                    return None;
                }
                out.push(Component::Word(value[start..end].to_owned()));
            }
        }
    }
    Some(out)
}

/// Whether `word` is a `<custom-ident>` usable as a grid line or area name:
/// an identifier that is not a CSS-wide keyword or `auto`/`default`.
fn is_custom_ident(word: &str) -> bool {
    let lower = word.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "auto" | "default" | "inherit" | "initial" | "unset" | "revert" | "revert-layer"
    ) {
        return false;
    }
    let mut chars = word.chars();
    let first = match chars.next() {
        Some('-') => match chars.next() {
            Some(c) => c,
            None => return false,
        },
        Some(c) => c,
        None => return false,
    };
    (first.is_alphabetic() || first == '_' || first == '-' || !first.is_ascii())
        && chars.all(|c| c.is_alphanumeric() || c == '_' || c == '-' || !c.is_ascii())
}

/// Whether `word` starts with the function `name(` and ends with `)`,
/// returning the arguments.
fn function<'a>(word: &'a str, name: &str) -> Option<&'a str> {
    let prefix = word.get(..name.len() + 1)?;
    (prefix.eq_ignore_ascii_case(&format!("{name}(")) && word.ends_with(')'))
        .then(|| &word[name.len() + 1..word.len() - 1])
}

/// Splits function arguments at top-level commas.
fn arguments(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0_usize;
    let mut start = 0;
    for (index, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(text[start..index].trim());
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(text[start..].trim());
    parts
}

/// Parses a non-negative `<length-percentage>`.
pub fn parse_length_percentage(word: &str) -> Option<LengthPercentage> {
    let lower = word.trim().to_ascii_lowercase();
    if ["calc(", "min(", "max(", "clamp("]
        .iter()
        .any(|name| lower.starts_with(name))
    {
        return lower
            .ends_with(')')
            .then_some(LengthPercentage::Calc(lower));
    }
    if let Some(percent) = parse_percentage(&lower) {
        return (percent >= 0.0).then_some(LengthPercentage::Percent(percent));
    }
    let length = parse_length(&lower)?;
    (length.value >= 0.0).then_some(LengthPercentage::Length(length))
}

/// Parses a `<track-breadth>`.
fn parse_breadth(word: &str) -> Option<TrackBreadth> {
    let lower = word.trim().to_ascii_lowercase();
    match lower.as_str() {
        "auto" => return Some(TrackBreadth::Auto),
        "min-content" => return Some(TrackBreadth::MinContent),
        "max-content" => return Some(TrackBreadth::MaxContent),
        _ => {}
    }
    if let Some(number) = lower.strip_suffix("fr")
        && let Some(flex) = parse_number(number)
    {
        return (flex >= 0.0 && flex.is_finite()).then_some(TrackBreadth::Flex(flex));
    }
    parse_length_percentage(&lower).map(TrackBreadth::Fixed)
}

/// Parses one `<track-size>`: a breadth, `minmax()`, or `fit-content()`.
pub fn parse_track_size(word: &str) -> Option<TrackSize> {
    if let Some(arguments_text) = function(word, "minmax") {
        let [min, max] = arguments(arguments_text)[..] else {
            return None;
        };
        let (min, max) = (parse_breadth(min)?, parse_breadth(max)?);
        if matches!(min, TrackBreadth::Flex(_)) {
            return None;
        }
        return Some(TrackSize::MinMax(min, max));
    }
    if let Some(argument) = function(word, "fit-content") {
        return parse_length_percentage(argument).map(TrackSize::FitContent);
    }
    parse_breadth(word).map(TrackSize::Breadth)
}

/// Parses a list of track sizes and line names (no `repeat()`), as inside
/// `repeat()`. Adjacent name groups merge.
fn parse_plain_tracks(components: &[Component]) -> Option<Vec<TrackListItem>> {
    let mut items: Vec<TrackListItem> = Vec::new();
    for component in components {
        match component {
            Component::Names(names) => {
                if let Some(TrackListItem::Names(previous)) = items.last_mut() {
                    previous.extend(names.iter().cloned());
                } else {
                    items.push(TrackListItem::Names(names.clone()));
                }
            }
            Component::Word(word) => items.push(TrackListItem::Size(parse_track_size(word)?)),
            Component::String(_) | Component::Slash => return None,
        }
    }
    Some(items)
}

/// Parses a `repeat(count, tracks)` function.
fn parse_repeat(arguments_text: &str) -> Option<TrackListItem> {
    let (count, tracks) = arguments_text.split_once(',')?;
    let count = match count.trim().to_ascii_lowercase().as_str() {
        "auto-fill" => RepeatCount::AutoFill,
        "auto-fit" => RepeatCount::AutoFit,
        number => {
            let count: u32 = number.parse().ok()?;
            if count == 0 {
                return None;
            }
            RepeatCount::Count(count.min(10_000))
        }
    };
    let items = parse_plain_tracks(&components(tracks)?)?;
    let sizes = items
        .iter()
        .filter(|item| matches!(item, TrackListItem::Size(_)))
        .count();
    if sizes == 0 {
        return None;
    }
    if matches!(count, RepeatCount::AutoFill | RepeatCount::AutoFit)
        && !items.iter().all(|item| match item {
            TrackListItem::Size(size) => size.is_fixed(),
            _ => true,
        })
    {
        return None;
    }
    Some(TrackListItem::Repeat(count, items))
}

/// Parses `grid-template-rows` / `grid-template-columns`: `none` or a track
/// list with line names and `repeat()`. `None` means invalid (including
/// the unsupported `subgrid` and `masonry`).
pub fn parse_track_list(value: &str) -> Option<TrackList> {
    let value = value.trim();
    if value.eq_ignore_ascii_case("none") {
        return Some(TrackList::default());
    }
    track_list_from(&components(value)?)
}

fn track_list_from(components: &[Component]) -> Option<TrackList> {
    let mut items: Vec<TrackListItem> = Vec::new();
    let mut auto_repeats = 0;
    for component in components {
        match component {
            Component::Word(word) if function(word, "repeat").is_some() => {
                let repeat = parse_repeat(function(word, "repeat")?)?;
                if let TrackListItem::Repeat(RepeatCount::AutoFill | RepeatCount::AutoFit, _) =
                    repeat
                {
                    auto_repeats += 1;
                }
                items.push(repeat);
            }
            Component::Names(names) => {
                if let Some(TrackListItem::Names(previous)) = items.last_mut() {
                    previous.extend(names.iter().cloned());
                } else {
                    items.push(TrackListItem::Names(names.clone()));
                }
            }
            Component::Word(word) => items.push(TrackListItem::Size(parse_track_size(word)?)),
            Component::String(_) | Component::Slash => return None,
        }
    }
    let tracks = items
        .iter()
        .filter(|item| !matches!(item, TrackListItem::Names(_)))
        .count();
    if tracks == 0 || auto_repeats > 1 {
        return None;
    }
    // With an automatic repetition, every other track must be fixed too.
    if auto_repeats == 1
        && !items.iter().all(|item| match item {
            TrackListItem::Size(size) => size.is_fixed(),
            TrackListItem::Repeat(_, inner) => inner.iter().all(|item| match item {
                TrackListItem::Size(size) => size.is_fixed(),
                _ => true,
            }),
            TrackListItem::Names(_) => true,
        })
    {
        return None;
    }
    Some(TrackList { items })
}

/// Parses `grid-auto-rows` / `grid-auto-columns`: one or more track sizes.
pub fn parse_track_sizes(value: &str) -> Option<Vec<TrackSize>> {
    let sizes = components(value)?
        .iter()
        .map(|component| match component {
            Component::Word(word) => parse_track_size(word),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    (!sizes.is_empty()).then_some(sizes)
}

/// Parses the cells of one `grid-template-areas` string: names, `None` for
/// null cell tokens (runs of `.`). `None` overall for a trash token.
fn area_cells(row: &str) -> Option<Vec<Option<String>>> {
    let mut cells = Vec::new();
    let mut chars = row.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
        } else if c == '.' {
            while chars.peek() == Some(&'.') {
                chars.next();
            }
            cells.push(None);
        } else if c.is_alphanumeric() || c == '-' || c == '_' || !c.is_ascii() {
            let mut name = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_alphanumeric() || c == '-' || c == '_' || !c.is_ascii() {
                    name.push(c);
                    chars.next();
                } else {
                    break;
                }
            }
            cells.push(Some(name));
        } else {
            return None;
        }
    }
    Some(cells)
}

/// Builds the named areas from the strings of `grid-template-areas`.
/// `None` when the rows differ in length, are empty, or a name does not
/// form a single filled rectangle.
fn areas_from_rows(rows: &[String]) -> Option<GridAreas> {
    let cells = rows
        .iter()
        .map(|row| area_cells(row))
        .collect::<Option<Vec<_>>>()?;
    let columns = cells.first()?.len();
    if columns == 0 || cells.iter().any(|row| row.len() != columns) {
        return None;
    }
    let mut areas: Vec<NamedArea> = Vec::new();
    for (row_index, row) in cells.iter().enumerate() {
        for (column_index, cell) in row.iter().enumerate() {
            let Some(name) = cell else { continue };
            if let Some(area) = areas.iter_mut().find(|area| &area.name == name) {
                area.row_end = area.row_end.max(row_index + 1);
                area.column_start = area.column_start.min(column_index);
                area.column_end = area.column_end.max(column_index + 1);
            } else {
                areas.push(NamedArea {
                    name: name.clone(),
                    row_start: row_index,
                    row_end: row_index + 1,
                    column_start: column_index,
                    column_end: column_index + 1,
                });
            }
        }
    }
    // Every area must be a rectangle that only its name fills.
    for area in &areas {
        let filled = (area.row_start..area.row_end).all(|row| {
            (area.column_start..area.column_end)
                .all(|column| cells[row][column].as_deref() == Some(area.name.as_str()))
        });
        let count: usize = cells
            .iter()
            .flatten()
            .filter(|cell| cell.as_deref() == Some(area.name.as_str()))
            .count();
        let size = (area.row_end - area.row_start) * (area.column_end - area.column_start);
        if !filled || count != size {
            return None;
        }
    }
    Some(GridAreas {
        rows: rows.len(),
        columns,
        areas,
    })
}

/// Parses `grid-template-areas`: `Some(None)` for `none`, `Some(Some(_))`
/// for valid strings, and `None` when invalid.
pub fn parse_grid_areas(value: &str) -> Option<Option<GridAreas>> {
    let value = value.trim();
    if value.eq_ignore_ascii_case("none") {
        return Some(None);
    }
    let rows = components(value)?
        .into_iter()
        .map(|component| match component {
            Component::String(text) => Some(text),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    areas_from_rows(&rows).map(Some)
}

/// Parses a `<grid-line>` value for `grid-row-start` and the other
/// placement longhands.
pub fn parse_grid_line(value: &str) -> Option<GridLine> {
    let words: Vec<&str> = value.split_whitespace().collect();
    if let [word] = words[..]
        && word.eq_ignore_ascii_case("auto")
    {
        return Some(GridLine::Auto);
    }
    if words.is_empty() || words.len() > 3 {
        return None;
    }
    let mut span = false;
    let mut number: Option<i32> = None;
    let mut name: Option<String> = None;
    for (index, word) in words.iter().enumerate() {
        if word.eq_ignore_ascii_case("span") {
            // `span` comes first or last, once.
            if span || (index != 0 && index != words.len() - 1) {
                return None;
            }
            span = true;
        } else if let Ok(integer) = word.parse::<i32>() {
            if number.is_some() {
                return None;
            }
            number = Some(integer.clamp(-10_000, 10_000));
        } else if is_custom_ident(word) {
            if name.is_some() {
                return None;
            }
            name = Some((*word).to_owned());
        } else {
            return None;
        }
    }
    if span {
        let count = number.unwrap_or(1);
        if count <= 0 || (number.is_none() && name.is_none()) {
            return None;
        }
        return Some(GridLine::Span {
            count: count as u32,
            name,
        });
    }
    match (number, name) {
        (Some(0), _) => None,
        (Some(index), name) => Some(GridLine::Line { index, name }),
        (None, Some(name)) if words.len() == 1 => Some(GridLine::Ident(name)),
        _ => None,
    }
}

/// Parses `grid-auto-flow`: `[row | column] || dense`.
pub fn parse_auto_flow(value: &str) -> Option<AutoFlow> {
    let mut flow = AutoFlow::default();
    let (mut axis, mut dense) = (false, false);
    let mut count = 0;
    for word in value.split_whitespace() {
        count += 1;
        match word.to_ascii_lowercase().as_str() {
            "row" if !axis => axis = true,
            "column" if !axis => {
                axis = true;
                flow.column = true;
            }
            "dense" if !dense => {
                dense = true;
                flow.dense = true;
            }
            _ => return None,
        }
    }
    (count > 0).then_some(flow)
}

/// Whether `value` is a valid value for the grid longhand
/// `property`; `None` when `property` is not a grid longhand.
pub(crate) fn validate_longhand(property: &str, value: &str) -> Option<bool> {
    Some(match property {
        "grid-template-rows" | "grid-template-columns" => parse_track_list(value).is_some(),
        "grid-template-areas" => parse_grid_areas(value).is_some(),
        "grid-auto-rows" | "grid-auto-columns" => parse_track_sizes(value).is_some(),
        "grid-auto-flow" => parse_auto_flow(value).is_some(),
        "grid-row-start" | "grid-row-end" | "grid-column-start" | "grid-column-end" => {
            parse_grid_line(value).is_some()
        }
        "row-gap" | "column-gap" => {
            value.eq_ignore_ascii_case("normal") || parse_length_percentage(value).is_some()
        }
        "justify-items" | "justify-self" => valid_justify(property, value),
        _ => return None,
    })
}

/// Validates `justify-items` and `justify-self` (CSS Box Alignment 3 §6).
fn valid_justify(property: &str, value: &str) -> bool {
    let value = value.to_ascii_lowercase();
    let words: Vec<&str> = value.split_whitespace().collect();
    let position = |word: &str| {
        matches!(
            word,
            "center"
                | "start"
                | "end"
                | "self-start"
                | "self-end"
                | "flex-start"
                | "flex-end"
                | "left"
                | "right"
        )
    };
    match words[..] {
        ["normal" | "stretch" | "baseline"] => true,
        ["auto"] => property == "justify-self",
        ["legacy"] => property == "justify-items",
        ["first" | "last", "baseline"] => true,
        ["legacy", "left" | "right" | "center"] | ["left" | "right" | "center", "legacy"] => {
            property == "justify-items"
        }
        ["safe" | "unsafe", word] => position(word),
        [word] => position(word),
        _ => false,
    }
}

/// Serializes a list of components back to text.
fn serialize(components: &[Component]) -> String {
    components
        .iter()
        .map(|component| match component {
            Component::Names(names) => format!("[{}]", names.join(" ")),
            Component::String(text) => format!("\"{}\"", text.replace('"', "\\\"")),
            Component::Slash => "/".to_owned(),
            Component::Word(word) => word.clone(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn declaration(property: &str, value: impl Into<String>) -> Declaration {
    Declaration {
        property: property.to_owned(),
        value: value.into(),
    }
}

/// The `grid-template` longhands for a `grid-template` value, as
/// `(rows, columns, areas)`; `None` when invalid.
fn template_longhands(value: &str) -> Option<(String, String, String)> {
    let value = value.trim();
    if value.eq_ignore_ascii_case("none") {
        return Some(("none".into(), "none".into(), "none".into()));
    }
    let parts = components(value)?;
    let slash = parts.iter().position(|part| *part == Component::Slash);
    let (before, after) = match slash {
        Some(index) => (&parts[..index], Some(&parts[index + 1..])),
        None => (&parts[..], None),
    };
    if after.is_some_and(|after| after.contains(&Component::Slash)) {
        return None;
    }
    if !before
        .iter()
        .any(|part| matches!(part, Component::String(_)))
    {
        // `<grid-template-rows> / <grid-template-columns>`.
        let after = after?;
        let rows = serialize(before);
        let columns = serialize(after);
        parse_track_list(&rows)?;
        parse_track_list(&columns)?;
        return Some((rows, columns, "none".into()));
    }
    // `[ <line-names>? <string> <track-size>? <line-names>? ]+ [ / <explicit-track-list> ]?`
    let mut rows: Vec<Component> = Vec::new();
    let mut strings = Vec::new();
    let mut index = 0;
    while index < before.len() {
        if let Component::Names(names) = &before[index] {
            match rows.last_mut() {
                Some(Component::Names(previous)) => previous.extend(names.iter().cloned()),
                _ => rows.push(Component::Names(names.clone())),
            }
            index += 1;
        }
        let Some(Component::String(text)) = before.get(index) else {
            return None;
        };
        strings.push(text.clone());
        index += 1;
        match before.get(index) {
            Some(Component::Word(word)) => {
                parse_track_size(word)?;
                if function(word, "repeat").is_some() {
                    return None;
                }
                rows.push(Component::Word(word.clone()));
                index += 1;
            }
            _ => rows.push(Component::Word("auto".into())),
        }
        if let Some(Component::Names(names)) = before.get(index) {
            rows.push(Component::Names(names.clone()));
            index += 1;
        }
    }
    areas_from_rows(&strings)?;
    let columns = match after {
        Some(after) => {
            let columns = serialize(after);
            let list = parse_track_list(&columns)?;
            if list.items.iter().any(|item| {
                matches!(
                    item,
                    TrackListItem::Repeat(RepeatCount::AutoFill | RepeatCount::AutoFit, _)
                )
            }) {
                return None;
            }
            columns
        }
        None => "none".into(),
    };
    let areas_text = strings
        .iter()
        .map(|row| format!("\"{}\"", row.replace('"', "\\\"")))
        .collect::<Vec<_>>()
        .join(" ");
    Some((serialize(&rows), columns, areas_text))
}

/// The `grid-auto-flow` and implicit track size from the auto-flow side of
/// a `grid` shorthand (`auto-flow dense? <track-size>*`).
fn auto_flow_side(parts: &[Component], column: bool) -> Option<(String, String)> {
    let mut dense = false;
    let mut auto_flow = false;
    let mut sizes = Vec::new();
    for part in parts {
        let Component::Word(word) = part else {
            return None;
        };
        match word.to_ascii_lowercase().as_str() {
            "auto-flow" if !auto_flow && sizes.is_empty() => auto_flow = true,
            "dense" if !dense && sizes.is_empty() => dense = true,
            _ => {
                parse_track_size(word)?;
                sizes.push(word.clone());
            }
        }
    }
    if !auto_flow {
        return None;
    }
    let flow = match (column, dense) {
        (false, false) => "row",
        (false, true) => "row dense",
        (true, false) => "column",
        (true, true) => "column dense",
    };
    let sizes = if sizes.is_empty() {
        "auto".to_owned()
    } else {
        sizes.join(" ")
    };
    Some((flow.to_owned(), sizes))
}

/// The longhands of a `grid` shorthand value; `None` when invalid.
fn grid_longhands(value: &str) -> Option<Vec<Declaration>> {
    let parts = components(value.trim())?;
    let slash = parts.iter().position(|part| *part == Component::Slash);
    let auto_flow_in = |parts: &[Component]| {
        parts.iter().any(
            |part| matches!(part, Component::Word(word) if word.eq_ignore_ascii_case("auto-flow")),
        )
    };
    if let Some(index) = slash {
        let (before, after) = (&parts[..index], &parts[index + 1..]);
        if auto_flow_in(before) {
            let (flow, rows) = auto_flow_side(before, false)?;
            let columns = serialize(after);
            parse_track_list(&columns)?;
            return Some(vec![
                declaration("grid-template-rows", "none"),
                declaration("grid-template-columns", columns),
                declaration("grid-template-areas", "none"),
                declaration("grid-auto-rows", rows),
                declaration("grid-auto-columns", "auto"),
                declaration("grid-auto-flow", flow),
            ]);
        }
        if auto_flow_in(after) {
            let (flow, columns) = auto_flow_side(after, true)?;
            let rows = serialize(before);
            parse_track_list(&rows)?;
            return Some(vec![
                declaration("grid-template-rows", rows),
                declaration("grid-template-columns", "none"),
                declaration("grid-template-areas", "none"),
                declaration("grid-auto-rows", "auto"),
                declaration("grid-auto-columns", columns),
                declaration("grid-auto-flow", flow),
            ]);
        }
    }
    let (rows, columns, areas) = template_longhands(value)?;
    Some(vec![
        declaration("grid-template-rows", rows),
        declaration("grid-template-columns", columns),
        declaration("grid-template-areas", areas),
        declaration("grid-auto-rows", "auto"),
        declaration("grid-auto-columns", "auto"),
        declaration("grid-auto-flow", "row"),
    ])
}

/// The end value a `grid-row` / `grid-column` / `grid-area` component
/// omitted after `start` takes: `start` itself when it is a bare name,
/// otherwise `auto`.
fn omitted_from(start: &str) -> String {
    match parse_grid_line(start) {
        Some(GridLine::Ident(name)) => name,
        _ => "auto".to_owned(),
    }
}

/// The longhands of `grid-row`, `grid-column`, or `grid-area`.
fn placement_longhands(property: &str, value: &str) -> Option<Vec<Declaration>> {
    let parts: Vec<String> = value
        .split('/')
        .map(|part| part.trim().to_owned())
        .collect();
    if parts.iter().any(|part| parse_grid_line(part).is_none()) {
        return None;
    }
    let longhands: Vec<(&str, String)> = match property {
        "grid-row" | "grid-column" => {
            if parts.len() > 2 {
                return None;
            }
            let end = parts
                .get(1)
                .cloned()
                .unwrap_or_else(|| omitted_from(&parts[0]));
            vec![("start", parts[0].clone()), ("end", end)]
        }
        _ => {
            if parts.len() > 4 {
                return None;
            }
            let row_start = parts[0].clone();
            let column_start = parts
                .get(1)
                .cloned()
                .unwrap_or_else(|| omitted_from(&row_start));
            let row_end = parts
                .get(2)
                .cloned()
                .unwrap_or_else(|| omitted_from(&row_start));
            let column_end = parts
                .get(3)
                .cloned()
                .unwrap_or_else(|| omitted_from(&column_start));
            return Some(vec![
                declaration("grid-row-start", row_start),
                declaration("grid-column-start", column_start),
                declaration("grid-row-end", row_end),
                declaration("grid-column-end", column_end),
            ]);
        }
    };
    Some(
        longhands
            .into_iter()
            .map(|(edge, value)| declaration(&format!("{property}-{edge}"), value))
            .collect(),
    )
}

/// The two longhands of a `place-*` shorthand, `<align> <justify>?`.
fn place_longhands(property: &str, value: &str) -> Option<Vec<Declaration>> {
    let target = &property["place-".len()..];
    let (align, justify) = (format!("align-{target}"), format!("justify-{target}"));
    let lower = value.trim().to_ascii_lowercase();
    // Each half may be several keywords (`first baseline`, `safe center`),
    // so try every split point and keep the first that validates.
    let words: Vec<&str> = lower.split_whitespace().collect();
    for split in 1..=words.len() {
        let first = words[..split].join(" ");
        let second = if split == words.len() {
            // One value sets both; a lone baseline value only aligns.
            match first.as_str() {
                "baseline" | "first baseline" | "last baseline" if target == "content" => {
                    "start".to_owned()
                }
                _ => first.clone(),
            }
        } else {
            words[split..].join(" ")
        };
        if crate::validate::is_valid_value(&align, &first)
            && crate::validate::is_valid_value(&justify, &second)
        {
            return Some(vec![
                declaration(&align, first),
                declaration(&justify, second),
            ]);
        }
    }
    None
}

/// Expands a grid or gap shorthand, or `None` when `property` is not one.
///
/// Handles `grid-template`, `grid` (the template forms and the
/// `auto-flow` forms), `grid-row`, `grid-column`, `grid-area`, `gap` and the
/// legacy `grid-gap`, the legacy `grid-row-gap` / `grid-column-gap`
/// aliases, and `place-items`, `place-content`, and `place-self`. An
/// invalid value expands to nothing; CSS-wide keywords are copied to every
/// longhand.
pub(crate) fn expand_shorthand(property: &str, value: &str) -> Option<Vec<Declaration>> {
    let longhands: &[&str] = match property {
        "grid-template" => &[
            "grid-template-rows",
            "grid-template-columns",
            "grid-template-areas",
        ],
        "grid" => &[
            "grid-template-rows",
            "grid-template-columns",
            "grid-template-areas",
            "grid-auto-rows",
            "grid-auto-columns",
            "grid-auto-flow",
        ],
        "grid-row" => &["grid-row-start", "grid-row-end"],
        "grid-column" => &["grid-column-start", "grid-column-end"],
        "grid-area" => &[
            "grid-row-start",
            "grid-column-start",
            "grid-row-end",
            "grid-column-end",
        ],
        "gap" | "grid-gap" => &["row-gap", "column-gap"],
        "grid-row-gap" => &["row-gap"],
        "grid-column-gap" => &["column-gap"],
        "place-items" => &["align-items", "justify-items"],
        "place-content" => &["align-content", "justify-content"],
        "place-self" => &["align-self", "justify-self"],
        _ => return None,
    };
    let trimmed = value.trim();
    if crate::shorthands::CSS_WIDE_KEYWORDS
        .iter()
        .any(|keyword| trimmed.eq_ignore_ascii_case(keyword))
    {
        return Some(
            longhands
                .iter()
                .map(|longhand| declaration(longhand, trimmed))
                .collect(),
        );
    }
    let expanded = match property {
        "grid-template" => template_longhands(trimmed).map(|(rows, columns, areas)| {
            vec![
                declaration("grid-template-rows", rows),
                declaration("grid-template-columns", columns),
                declaration("grid-template-areas", areas),
            ]
        }),
        "grid" => grid_longhands(trimmed),
        "grid-row" | "grid-column" | "grid-area" => placement_longhands(property, trimmed),
        "gap" | "grid-gap" => {
            let parts = crate::shorthands::split_components(trimmed);
            match parts[..] {
                [both] => Some(vec![
                    declaration("row-gap", both),
                    declaration("column-gap", both),
                ]),
                [row, column] => Some(vec![
                    declaration("row-gap", row),
                    declaration("column-gap", column),
                ]),
                _ => None,
            }
            .filter(|longhands| {
                longhands.iter().all(|longhand| {
                    crate::validate::is_valid_value(&longhand.property, &longhand.value)
                })
            })
        }
        "grid-row-gap" | "grid-column-gap" => Some(vec![declaration(longhands[0], trimmed)]),
        _ => place_longhands(property, trimmed),
    };
    if expanded.is_none() {
        log::debug!("dropping invalid {property} shorthand value `{value}`");
    }
    Some(expanded.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expanded(property: &str, value: &str) -> Vec<(String, String)> {
        expand_shorthand(property, value)
            .expect("a grid shorthand")
            .into_iter()
            .map(|declaration| (declaration.property, declaration.value))
            .collect()
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(property, value)| ((*property).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn track_lists_parse_names_repeat_minmax_and_fit_content() {
        let list = parse_track_list(
            "[full-start] minmax(1em, 1fr) [main-start] repeat(2, [a] 10px) fit-content(40%) [full-end]",
        )
        .expect("valid track list");
        assert_eq!(list.items.len(), 6);
        assert_eq!(
            list.items[0],
            TrackListItem::Names(vec!["full-start".into()])
        );
        assert!(matches!(
            list.items[1],
            TrackListItem::Size(TrackSize::MinMax(TrackBreadth::Fixed(_), TrackBreadth::Flex(f))) if f == 1.0
        ));
        assert!(matches!(
            &list.items[3],
            TrackListItem::Repeat(RepeatCount::Count(2), inner) if inner.len() == 2
        ));
        assert!(parse_track_list("repeat(auto-fill, minmax(200px, 1fr))").is_some());
        assert!(parse_track_list("none").is_some_and(|list| list.items.is_empty()));
    }

    #[test]
    fn invalid_track_lists_are_rejected() {
        for value in [
            "subgrid",
            "masonry",
            "minmax(1fr, 2fr)",
            "repeat(auto-fill, 1fr)",
            "repeat(auto-fill, 10px) repeat(auto-fit, 10px)",
            "repeat(auto-fill, 10px) auto",
            "repeat(0, 10px)",
            "-5px",
            "[a",
            "10px / 20px",
            "[span] 1fr",
        ] {
            assert!(parse_track_list(value).is_none(), "{value}");
        }
    }

    #[test]
    fn areas_must_be_rectangles_of_equal_rows() {
        let areas = parse_grid_areas("\"head head\" \"nav main\" \". foot\"")
            .expect("valid")
            .expect("not none");
        assert_eq!((areas.rows, areas.columns), (3, 2));
        assert_eq!(
            areas.areas[0],
            NamedArea {
                name: "head".into(),
                row_start: 0,
                row_end: 1,
                column_start: 0,
                column_end: 2
            }
        );
        assert!(parse_grid_areas("\"a b\" \"a\"").is_none());
        assert!(parse_grid_areas("\"a b a\"").is_none());
        assert!(parse_grid_areas("\"a b\" \"b a\"").is_none());
        assert!(parse_grid_areas("\"a ...\" \"a ..\"").is_some());
        assert!(parse_grid_areas("\"a $\"").is_none());
    }

    #[test]
    fn grid_lines_parse_numbers_spans_and_names() {
        assert_eq!(parse_grid_line("auto"), Some(GridLine::Auto));
        assert_eq!(
            parse_grid_line("-1"),
            Some(GridLine::Line {
                index: -1,
                name: None
            })
        );
        assert_eq!(
            parse_grid_line("span 2"),
            Some(GridLine::Span {
                count: 2,
                name: None
            })
        );
        assert_eq!(
            parse_grid_line("2 col"),
            Some(GridLine::Line {
                index: 2,
                name: Some("col".into())
            })
        );
        assert_eq!(
            parse_grid_line("col span"),
            Some(GridLine::Span {
                count: 1,
                name: Some("col".into())
            })
        );
        assert_eq!(
            parse_grid_line("main"),
            Some(GridLine::Ident("main".into()))
        );
        for invalid in [
            "0",
            "span 0",
            "span",
            "span -1",
            "1 2",
            "a b",
            "span 1 span",
        ] {
            assert_eq!(parse_grid_line(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn auto_flow_parses_axis_and_dense() {
        assert_eq!(
            parse_auto_flow("dense column"),
            Some(AutoFlow {
                column: true,
                dense: true
            })
        );
        assert_eq!(parse_auto_flow("row"), Some(AutoFlow::default()));
        assert_eq!(parse_auto_flow("row column"), None);
    }

    #[test]
    fn placement_shorthands_copy_names_and_default_to_auto() {
        assert_eq!(
            expanded("grid-row", "1 / span 2"),
            pairs(&[("grid-row-start", "1"), ("grid-row-end", "span 2")])
        );
        assert_eq!(
            expanded("grid-column", "main"),
            pairs(&[("grid-column-start", "main"), ("grid-column-end", "main")])
        );
        assert_eq!(
            expanded("grid-column", "2"),
            pairs(&[("grid-column-start", "2"), ("grid-column-end", "auto")])
        );
        assert_eq!(
            expanded("grid-area", "hd"),
            pairs(&[
                ("grid-row-start", "hd"),
                ("grid-column-start", "hd"),
                ("grid-row-end", "hd"),
                ("grid-column-end", "hd"),
            ])
        );
        assert_eq!(
            expanded("grid-area", "1 / 2 / 3"),
            pairs(&[
                ("grid-row-start", "1"),
                ("grid-column-start", "2"),
                ("grid-row-end", "3"),
                ("grid-column-end", "auto"),
            ])
        );
        assert!(expanded("grid-row", "1 / 2 / 3").is_empty());
    }

    #[test]
    fn grid_template_shorthand_splits_rows_columns_and_areas() {
        assert_eq!(
            expanded("grid-template", "auto 1fr / 100px 1fr"),
            pairs(&[
                ("grid-template-rows", "auto 1fr"),
                ("grid-template-columns", "100px 1fr"),
                ("grid-template-areas", "none"),
            ])
        );
        assert_eq!(
            expanded(
                "grid-template",
                "[top] \"a a\" 40px [mid] \"b c\" / [l] 1fr 2fr"
            ),
            pairs(&[
                ("grid-template-rows", "[top] 40px [mid] auto"),
                ("grid-template-columns", "[l] 1fr 2fr"),
                ("grid-template-areas", "\"a a\" \"b c\""),
            ])
        );
        assert!(expanded("grid-template", "\"a\" \"b c\"").is_empty());
    }

    #[test]
    fn grid_shorthand_handles_template_and_auto_flow_forms() {
        assert_eq!(
            expanded("grid", "auto-flow dense 40px / 1fr 1fr"),
            pairs(&[
                ("grid-template-rows", "none"),
                ("grid-template-columns", "1fr 1fr"),
                ("grid-template-areas", "none"),
                ("grid-auto-rows", "40px"),
                ("grid-auto-columns", "auto"),
                ("grid-auto-flow", "row dense"),
            ])
        );
        assert_eq!(
            expanded("grid", "100px / auto-flow")[5],
            ("grid-auto-flow".to_owned(), "column".to_owned())
        );
        assert_eq!(
            expanded("grid", "none")[0],
            ("grid-template-rows".to_owned(), "none".to_owned())
        );
    }

    #[test]
    fn gap_and_place_shorthands_expand_to_both_axes() {
        assert_eq!(
            expanded("gap", "10px 2em"),
            pairs(&[("row-gap", "10px"), ("column-gap", "2em")])
        );
        assert_eq!(
            expanded("grid-gap", "5%"),
            pairs(&[("row-gap", "5%"), ("column-gap", "5%")])
        );
        assert!(expanded("gap", "red").is_empty());
        assert_eq!(
            expanded("place-items", "center"),
            pairs(&[("align-items", "center"), ("justify-items", "center")])
        );
        assert_eq!(
            expanded("place-content", "space-between end"),
            pairs(&[
                ("align-content", "space-between"),
                ("justify-content", "end")
            ])
        );
        assert_eq!(
            expanded("place-self", "first baseline end"),
            pairs(&[("align-self", "first baseline"), ("justify-self", "end")])
        );
        assert_eq!(
            expanded("place-self", "auto"),
            pairs(&[("align-self", "auto"), ("justify-self", "auto")])
        );
    }
}
