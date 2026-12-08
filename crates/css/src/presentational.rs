//! Presentational hints: legacy HTML attributes that style elements
//! (HTML Standard §15, "Rendering").
//!
//! Attributes such as `<td width="25%" valign="top" bgcolor="#eee">` map to
//! CSS declarations that the cascade treats as author-level rules with zero
//! specificity placed before every author style sheet (HTML §15.1), so any
//! author rule overrides them while they still override the user-agent
//! style sheet. Attribute-selector mappings that need no value parsing,
//! such as `align`, live in the user-agent style sheet instead.

use html::{HTMLDocument, NodeID, NodeKind};

use crate::matching::attribute;

/// The presentational hints for the element `node` of `document`, as a CSS
/// declaration block (`property: value; ...`), or an empty string when it
/// has none.
///
/// Supported mappings: `bgcolor` (body, table and its parts) and `text`
/// (body); `width` and `height` on tables, cells, rows, columns, and `hr`;
/// `valign` and `nowrap` on table parts; `cellspacing`, `cellpadding`, and
/// `border` on tables (cell padding and borders apply to the table's own
/// cells); `width`, `height`, `border`, `hspace`, `vspace`, and `align` on
/// `img`; `width` and `height` on `video`, `iframe`, `embed`, `canvas`, and
/// `object`; `color`,
/// `face`, and `size` on `font`; and `size`, `color`, and `noshade` on `hr`.
///
/// Limitations: `frame` and `rules` on tables, `link`/`vlink`/`alink` on
/// `body`, and the quirks-mode-only mappings are not implemented.
pub(crate) fn presentational_hints(document: &HTMLDocument, node: NodeID) -> String {
    let Some(NodeKind::Element(element)) = document.get_node(node).map(|node| node.get_kind())
    else {
        return String::new();
    };
    if *element.get_namespace() != html::Namespace::Html {
        return String::new();
    }
    let attr = |name: &str| attribute(element, name);
    let mut hints = Hints::default();
    match element.get_name().as_str() {
        "body" => {
            hints.color("background-color", attr("bgcolor"));
            hints.color("color", attr("text"));
        }
        "table" => {
            hints.color("background-color", attr("bgcolor"));
            hints.dimension("width", attr("width"), false);
            hints.dimension("height", attr("height"), true);
            if let Some(spacing) = attr("cellspacing").and_then(parse_non_negative_integer) {
                hints.push("border-spacing", format!("{spacing}px"));
            }
            if let Some(border) = table_border(element) {
                // HTML §15.3.8: the table's own border is `outset`, gray.
                hints.push("border", format!("{border}px outset gray"));
            }
        }
        "td" | "th" => {
            hints.color("background-color", attr("bgcolor"));
            hints.dimension("width", attr("width"), false);
            hints.dimension("height", attr("height"), false);
            hints.vertical_align(attr("valign"));
            if attr("nowrap").is_some() {
                hints.push("white-space", "nowrap".to_owned());
            }
            if let Some(table) = owning_table(document, node) {
                if let Some(padding) =
                    attribute(table, "cellpadding").and_then(parse_non_negative_integer)
                {
                    hints.push("padding", format!("{padding}px"));
                }
                if table_border(table).is_some() {
                    hints.push("border", "1px inset gray".to_owned());
                }
            }
        }
        "tr" => {
            hints.color("background-color", attr("bgcolor"));
            hints.dimension("height", attr("height"), true);
            hints.vertical_align(attr("valign"));
        }
        "thead" | "tbody" | "tfoot" => {
            hints.color("background-color", attr("bgcolor"));
            hints.dimension("height", attr("height"), true);
            hints.vertical_align(attr("valign"));
        }
        "col" | "colgroup" => {
            hints.dimension("width", attr("width"), true);
            hints.vertical_align(attr("valign"));
        }
        "video" | "iframe" | "embed" | "canvas" | "object" => {
            hints.dimension("width", attr("width"), true);
            hints.dimension("height", attr("height"), true);
        }
        "img" => {
            // HTML §15.4.3 maps the dimension attributes to `width` and
            // `height`, so an author `width: auto` overrides them.
            hints.dimension("width", attr("width"), true);
            hints.dimension("height", attr("height"), true);
            if let Some(border) = attr("border").and_then(parse_non_negative_integer) {
                hints.push("border", format!("{border}px solid"));
            }
            hints.dimension("margin-left", attr("hspace"), true);
            hints.dimension("margin-right", attr("hspace"), true);
            hints.dimension("margin-top", attr("vspace"), true);
            hints.dimension("margin-bottom", attr("vspace"), true);
            match attr("align").map(str::to_ascii_lowercase).as_deref() {
                Some("left") => hints.push("float", "left".to_owned()),
                Some("right") => hints.push("float", "right".to_owned()),
                Some("top") => hints.push("vertical-align", "top".to_owned()),
                Some("middle" | "center" | "absmiddle") => {
                    hints.push("vertical-align", "middle".to_owned());
                }
                Some("bottom" | "baseline") => {
                    hints.push("vertical-align", "baseline".to_owned());
                }
                _ => {}
            }
        }
        "font" => {
            hints.color("color", attr("color"));
            if let Some(face) = attr("face").filter(|face| !face.trim().is_empty()) {
                hints.push("font-family", face.to_owned());
            }
            if let Some(size) = attr("size").and_then(font_size_keyword) {
                hints.push("font-size", size.to_owned());
            }
        }
        "hr" => {
            hints.dimension("width", attr("width"), false);
            if let Some(size) = attr("size").and_then(parse_non_negative_integer) {
                // HTML §15.3.10: `size` sets the rule's height, drawn as
                // its top and bottom borders.
                let half = size.max(1) as f32 / 2.0;
                hints.push("height", "0".to_owned());
                hints.push("border-top-width", format!("{half}px"));
                hints.push("border-bottom-width", format!("{half}px"));
            }
            if let Some(color) = attr("color").and_then(legacy_color) {
                hints.push("border-style", "solid".to_owned());
                hints.push("border-color", color.clone());
                hints.push("background-color", color);
            } else if attr("noshade").is_some() {
                hints.push("border-style", "solid".to_owned());
                hints.push("border-color", "gray".to_owned());
                hints.push("background-color", "gray".to_owned());
            }
        }
        _ => {}
    }
    hints.0
}

/// A declaration block being built.
#[derive(Default)]
struct Hints(String);

impl Hints {
    fn push(&mut self, property: &str, value: String) {
        self.0.push_str(property);
        self.0.push(':');
        self.0.push_str(&value);
        self.0.push(';');
    }

    /// Maps a legacy color attribute value to `property`.
    fn color(&mut self, property: &str, value: Option<&str>) {
        if let Some(color) = value.and_then(legacy_color) {
            self.push(property, color);
        }
    }

    /// Maps a dimension attribute (`272`, `25%`) to `property`; zero is
    /// ignored unless `allow_zero`, as HTML §15.1 says for most `width`
    /// attributes.
    fn dimension(&mut self, property: &str, value: Option<&str>, allow_zero: bool) {
        if let Some((amount, percent)) = value.and_then(parse_dimension)
            && (allow_zero || amount > 0.0)
        {
            let unit = if percent { "%" } else { "px" };
            self.push(property, format!("{amount}{unit}"));
        }
    }

    /// Maps a `valign` value to `vertical-align`.
    fn vertical_align(&mut self, value: Option<&str>) {
        let keyword = match value
            .map(|value| value.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("top") => "top",
            Some("middle" | "center") => "middle",
            Some("bottom") => "bottom",
            Some("baseline") => "baseline",
            _ => return,
        };
        self.push("vertical-align", keyword.to_owned());
    }
}

/// The nearest `table` ancestor of a cell, stopping at the first one, so a
/// nested table's `cellpadding` does not reach the outer table's cells.
fn owning_table(document: &HTMLDocument, cell: NodeID) -> Option<&html::ElementData> {
    let mut current = document.get_node(cell)?.get_parent();
    while let Some(id) = current {
        let node = document.get_node(id)?;
        if let NodeKind::Element(element) = node.get_kind()
            && element.get_name() == "table"
        {
            return Some(element);
        }
        current = node.get_parent();
    }
    None
}

/// The width a table's `border` attribute gives it, if any: its value, or
/// 1 when it is present but empty or not a number (HTML §15.3.8). Zero
/// means no border.
fn table_border(table: &html::ElementData) -> Option<u32> {
    let value = attribute(table, "border")?;
    let width = parse_non_negative_integer(value).unwrap_or(1);
    (width > 0).then_some(width)
}

/// HTML's "rules for parsing dimension values" (§2.3.4.4): leading
/// whitespace, digits with an optional fraction, and an optional `%`;
/// anything after is ignored. Returns the number and whether it was a
/// percentage.
pub(crate) fn parse_dimension(value: &str) -> Option<(f32, bool)> {
    let value = value.trim_start();
    let digits = value
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(value.len());
    if digits == 0 {
        return None;
    }
    let mut end = digits;
    if value[end..].starts_with('.') {
        let fraction = value[end + 1..]
            .find(|character: char| !character.is_ascii_digit())
            .unwrap_or(value.len() - end - 1);
        if fraction > 0 {
            end += 1 + fraction;
        }
    }
    let amount: f32 = value[..end].parse().ok()?;
    let percent = value[end..].starts_with('%');
    Some((amount, percent))
}

/// HTML's "rules for parsing non-negative integers" (§2.3.4.2).
fn parse_non_negative_integer(value: &str) -> Option<u32> {
    let value = value.trim_start();
    let value = value.strip_prefix('+').unwrap_or(value);
    let digits = value
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(value.len());
    value[..digits].parse().ok()
}

/// HTML's "rules for parsing a legacy color value" (§2.3.6), returning a
/// CSS color: CSS named and `#rgb`/`#rrggbb` colors are used as written,
/// `transparent` and empty values are ignored, and any other string is
/// turned into a hex color by the legacy algorithm (so `bgcolor="ffffff"`
/// is white, as in other browsers).
pub(crate) fn legacy_color(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value.eq_ignore_ascii_case("transparent") {
        return None;
    }
    if crate::color::parse_color(value).is_some() && !value.contains('(') {
        return Some(value.to_owned());
    }
    // §2.3.6 step 9 onwards: non-hex characters become zeros, the string is
    // padded to a multiple of three, split into three components, and each
    // trimmed to its last eight then first two significant characters.
    let mut digits: Vec<char> = value
        .trim_start_matches('#')
        .chars()
        .take(128)
        .map(|character| {
            if character.is_ascii_hexdigit() {
                character
            } else {
                '0'
            }
        })
        .collect();
    if digits.is_empty() {
        return None;
    }
    while !digits.len().is_multiple_of(3) || digits.is_empty() {
        digits.push('0');
    }
    let mut length = digits.len() / 3;
    let mut components: Vec<&[char]> = digits.chunks(length).collect();
    if length > 8 {
        components = components
            .into_iter()
            .map(|component| &component[length - 8..])
            .collect();
        length = 8;
    }
    while length > 2 && components.iter().all(|component| component[0] == '0') {
        components = components
            .into_iter()
            .map(|component| &component[1..])
            .collect();
        length -= 1;
    }
    let hex: String = components
        .into_iter()
        .flat_map(|component| {
            let mut pair: Vec<char> = component.iter().take(2).copied().collect();
            if pair.len() == 1 {
                pair.insert(0, '0');
            }
            pair
        })
        .collect();
    Some(format!("#{hex}"))
}

/// The `font-size` a `<font size>` value maps to (HTML §15.3.4): `1`–`7`,
/// or `+n`/`-n` relative to 3, clamped to 1–7.
fn font_size_keyword(value: &str) -> Option<&'static str> {
    let value = value.trim();
    let (relative, digits) = match value.as_bytes().first()? {
        b'+' => (Some(1), &value[1..]),
        b'-' => (Some(-1), &value[1..]),
        _ => (None, value),
    };
    let number = parse_non_negative_integer(digits)? as i64;
    let size = match relative {
        Some(sign) => 3 + sign * number,
        None => number,
    }
    .clamp(1, 7);
    Some(match size {
        1 => "x-small",
        2 => "small",
        3 => "medium",
        4 => "large",
        5 => "x-large",
        6 => "xx-large",
        _ => "xxx-large",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hints(markup: &str, name: &str) -> String {
        let document = html::parse_raw_html(markup);
        let index = document
            .get_nodes()
            .iter()
            .position(
                |node| matches!(node.get_kind(), NodeKind::Element(e) if e.get_name() == name),
            )
            .expect("element exists");
        presentational_hints(&document, NodeID::new(index))
    }

    #[test]
    fn dimension_values_follow_the_html_parsing_rules() {
        assert_eq!(parse_dimension("272"), Some((272.0, false)));
        assert_eq!(parse_dimension(" 25%"), Some((25.0, true)));
        assert_eq!(parse_dimension("12.5px"), Some((12.5, false)));
        assert_eq!(parse_dimension("7."), Some((7.0, false)));
        assert_eq!(parse_dimension("auto"), None);
        assert_eq!(parse_dimension(""), None);
    }

    #[test]
    fn legacy_colors_accept_css_colors_and_bare_hex() {
        assert_eq!(legacy_color("#fff").as_deref(), Some("#fff"));
        assert_eq!(legacy_color("White").as_deref(), Some("White"));
        assert_eq!(legacy_color("ffffff").as_deref(), Some("#ffffff"));
        assert_eq!(legacy_color("#e8e8e8").as_deref(), Some("#e8e8e8"));
        // The legacy algorithm's well-known example.
        assert_eq!(legacy_color("chucknorris").as_deref(), Some("#c00000"));
        assert_eq!(legacy_color("transparent"), None);
        assert_eq!(legacy_color(""), None);
    }

    #[test]
    fn table_cells_map_size_alignment_and_their_tables_padding() {
        let markup = "<table cellpadding=4 cellspacing=0 border><tr valign=top>\
                      <td width=25% nowrap bgcolor=#eee height=0>x</td></tr></table>";
        assert_eq!(
            hints(markup, "td"),
            "background-color:#eee;width:25%;white-space:nowrap;\
             padding:4px;border:1px inset gray;"
        );
        assert_eq!(hints(markup, "tr"), "vertical-align:top;");
        assert_eq!(
            hints(markup, "table"),
            "border-spacing:0px;border:1px outset gray;"
        );
        // Zero widths on cells are ignored.
        assert_eq!(hints("<table><tr><td width=0>", "td"), "");
    }

    #[test]
    fn nested_tables_do_not_inherit_the_outer_cellpadding() {
        let markup = "<table cellpadding=9><tr><td><table><tr><th>in</table></table>";
        assert_eq!(hints(markup, "th"), "");
    }

    #[test]
    fn images_fonts_and_rules_map_their_attributes() {
        assert_eq!(
            hints("<img border=0 hspace=4 align=right>", "img"),
            "border:0px solid;margin-left:4px;margin-right:4px;float:right;"
        );
        assert_eq!(
            hints("<img width=500 height=0>", "img"),
            "width:500px;height:0px;"
        );
        assert_eq!(hints("<video width=50%>", "video"), "width:50%;");
        assert_eq!(
            hints("<font color=red face='Arial' size=+1>", "font"),
            "color:red;font-family:Arial;font-size:large;"
        );
        assert_eq!(hints("<font size=9>", "font"), "font-size:xxx-large;");
        assert_eq!(
            hints("<hr width=50% noshade>", "hr"),
            "width:50%;border-style:solid;border-color:gray;background-color:gray;"
        );
        assert_eq!(
            hints("<body bgcolor=#fff text=black>", "body"),
            "background-color:#fff;color:black;"
        );
        assert_eq!(hints("<div width=5>", "div"), "");
    }
}
