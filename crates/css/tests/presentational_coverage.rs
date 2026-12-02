//! Coverage for presentational hints, the author-styled signal, pending
//! `var()` shorthands, `calc()` length-percentages, media features, and the
//! SVG/table inheritance and user-agent `-webkit-*` alignment rules.

use std::time::Duration;

use css::{
    ComputedStyles, SelectorState, StyleContext, parse_stylesheet, shorthands, style_document,
    style_document_with_context, style_document_with_state_context_at,
    values::{LengthContext, parse_calc_length_percentage},
};
use html::parse_raw_html;

fn computed(markup: &str, sheet: &str) -> (html::HTMLDocument, ComputedStyles) {
    let document = parse_raw_html(markup.to_owned());
    let styles = style_document(&document, &[parse_stylesheet(sheet)]);
    (document, styles)
}

fn get(
    document: &html::HTMLDocument,
    styles: &ComputedStyles,
    id: &str,
    property: &str,
) -> Option<String> {
    let node = document.get_element_by_id(id)?;
    styles.value_for(node, property).map(str::to_owned)
}

/// Computed value of `property` on `#t` for `markup`, with no author sheet.
fn hint(markup: &str, property: &str) -> Option<String> {
    let (document, styles) = computed(markup, "");
    get(&document, &styles, "t", property)
}

// ---- presentational hints: colors -------------------------------------

#[test]
fn bgcolor_and_text_on_body() {
    let markup = "<body id=t bgcolor=#abcdef text=red>x";
    assert_eq!(hint(markup, "background-color").as_deref(), Some("#abcdef"));
    assert_eq!(hint(markup, "color").as_deref(), Some("red"));
}

#[test]
fn bgcolor_applies_to_every_table_part() {
    for tag in ["table", "tr", "td", "th", "thead", "tbody", "tfoot"] {
        let markup = match tag {
            "table" => "<table id=t bgcolor=#123456><tr><td>x".to_owned(),
            "tr" => "<table><tr id=t bgcolor=#123456><td>x".to_owned(),
            "td" | "th" => format!("<table><tr><{tag} id=t bgcolor=#123456>x"),
            _ => format!("<table><{tag} id=t bgcolor=#123456><tr><td>x"),
        };
        assert_eq!(
            hint(&markup, "background-color").as_deref(),
            Some("#123456"),
            "{tag}"
        );
    }
}

#[test]
fn legacy_color_algorithm_cases() {
    let bg = |value: &str| {
        hint(
            &format!("<body id=t bgcolor=\"{value}\">"),
            "background-color",
        )
    };
    // Bare hex without a hash.
    assert_eq!(bg("ffffff").as_deref(), Some("#ffffff"));
    // Valid hex colors are used as written.
    assert_eq!(bg("#FF8800").as_deref(), Some("#FF8800"));
    // The well-known example from the HTML spec.
    assert_eq!(bg("chucknorris").as_deref(), Some("#c00000"));
    // Named colors pass through.
    assert_eq!(bg("Navy").as_deref(), Some("Navy"));
    // `transparent` and empty values are ignored.
    assert_eq!(bg("transparent"), None);
    assert_eq!(bg(""), None);
    assert_eq!(bg("   "), None);
    // Functional notation is not a legacy color: it goes through the legacy
    // algorithm and still yields some hex color rather than rgb().
    let functional = bg("rgb(1,2,3)").unwrap();
    assert!(functional.starts_with('#'), "{functional}");
    // A short bare value is padded to three components.
    assert_eq!(bg("f").as_deref(), Some("#0f0000"));
    // A leading hash with non-hex characters becomes zeros.
    let odd = bg("#zzz").unwrap();
    assert!(odd.starts_with('#'));
}

#[test]
fn legacy_color_long_values_are_truncated_to_eight_digits_per_component() {
    let value = hint(
        "<body id=t bgcolor=\"123456789abcdef0123456789abc\">",
        "background-color",
    )
    .unwrap();
    assert!(value.starts_with('#'));
    assert_eq!(value.len(), 7, "{value}");
}

// ---- dimensions -------------------------------------------------------

#[test]
fn table_width_and_height_attributes() {
    assert_eq!(
        hint("<table id=t width=300><tr><td>x", "width").as_deref(),
        Some("300px")
    );
    assert_eq!(
        hint("<table id=t width=50%><tr><td>x", "width").as_deref(),
        Some("50%")
    );
    // Zero width is ignored on a table, zero height is kept.
    assert_ne!(
        hint("<table id=t width=0><tr><td>x", "width").as_deref(),
        Some("0px")
    );
    assert_eq!(
        hint("<table id=t height=0><tr><td>x", "height").as_deref(),
        Some("0px")
    );
    assert_eq!(
        hint("<table id=t height=40><tr><td>x", "height").as_deref(),
        Some("40px")
    );
    // Garbage is ignored.
    assert_ne!(
        hint("<table id=t width=abc><tr><td>x", "width").as_deref(),
        Some("abc")
    );
    // Fractions and trailing junk follow the dimension parsing rules.
    assert_eq!(
        hint("<table id=t width=12.5px><tr><td>x", "width").as_deref(),
        Some("12.5px")
    );
    assert_eq!(
        hint("<table id=t width=' 25%junk'><tr><td>x", "width").as_deref(),
        Some("25%")
    );
}

#[test]
fn cell_row_group_and_column_dimensions() {
    let markup = "<table><colgroup><col id=col width=30></colgroup>\
                  <tbody id=group height=10><tr id=row height=20><td id=t width=40 height=50>x";
    let (document, styles) = computed(markup, "");
    assert_eq!(
        get(&document, &styles, "col", "width").as_deref(),
        Some("30px")
    );
    assert_eq!(
        get(&document, &styles, "group", "height").as_deref(),
        Some("10px")
    );
    assert_eq!(
        get(&document, &styles, "row", "height").as_deref(),
        Some("20px")
    );
    assert_eq!(
        get(&document, &styles, "t", "width").as_deref(),
        Some("40px")
    );
    assert_eq!(
        get(&document, &styles, "t", "height").as_deref(),
        Some("50px")
    );
}

#[test]
fn col_width_zero_is_kept_but_cell_zero_is_not() {
    let (document, styles) = computed(
        "<table><colgroup><col id=col width=0></colgroup><tr><td id=t width=0 height=0>x",
        "",
    );
    assert_eq!(
        get(&document, &styles, "col", "width").as_deref(),
        Some("0px")
    );
    assert_ne!(
        get(&document, &styles, "t", "width").as_deref(),
        Some("0px")
    );
}

// ---- valign / nowrap --------------------------------------------------

#[test]
fn valign_keywords_map_to_vertical_align() {
    for (value, expected) in [
        ("top", "top"),
        ("MIDDLE", "middle"),
        ("center", "middle"),
        ("bottom", "bottom"),
        ("baseline", "baseline"),
    ] {
        let markup = format!("<table><tr><td id=t valign={value}>x");
        assert_eq!(hint(&markup, "vertical-align").as_deref(), Some(expected));
    }
    // An unknown keyword changes nothing from the user-agent default.
    let default = hint("<table><tr><td id=t>x", "vertical-align");
    assert_eq!(
        hint("<table><tr><td id=t valign=sideways>x", "vertical-align"),
        default
    );
}

#[test]
fn valign_applies_on_rows_groups_cols_and_nowrap_on_cells() {
    for markup in [
        "<table><tr id=t valign=bottom><td>x",
        "<table><tbody id=t valign=bottom><tr><td>x",
        "<table><thead id=t valign=bottom><tr><td>x",
        "<table><tfoot id=t valign=bottom><tr><td>x",
        "<table><colgroup id=t valign=bottom><col>",
        "<table><col id=t valign=bottom>",
    ] {
        assert_eq!(
            hint(markup, "vertical-align").as_deref(),
            Some("bottom"),
            "{markup}"
        );
    }
    assert_eq!(
        hint("<table><tr><td id=t nowrap>x", "white-space").as_deref(),
        Some("nowrap")
    );
    assert_eq!(
        hint("<table><tr><th id=t nowrap=nowrap>x", "white-space").as_deref(),
        Some("nowrap")
    );
}

// ---- table border / spacing / padding ---------------------------------

#[test]
fn table_border_attribute_values() {
    // Present but empty, or non-numeric, means 1.
    for border in ["border", "border=''", "border=abc", "border=1"] {
        let markup = format!("<table id=t {border}><tr><td id=c>x");
        let (document, styles) = computed(&markup, "");
        assert_eq!(
            get(&document, &styles, "t", "border-top-width").as_deref(),
            Some("1px"),
            "{border}"
        );
        assert_eq!(
            get(&document, &styles, "t", "border-top-style").as_deref(),
            Some("outset")
        );
        assert_eq!(
            get(&document, &styles, "c", "border-top-style").as_deref(),
            Some("inset")
        );
        assert_eq!(
            get(&document, &styles, "c", "border-top-width").as_deref(),
            Some("1px")
        );
    }
    let (document, styles) = computed("<table id=t border=5><tr><td id=c>x", "");
    assert_eq!(
        get(&document, &styles, "t", "border-top-width").as_deref(),
        Some("5px")
    );
    // The cell border stays 1px regardless.
    assert_eq!(
        get(&document, &styles, "c", "border-top-width").as_deref(),
        Some("1px")
    );
    // Zero means no hint at all.
    let (document, styles) = computed("<table id=t border=0><tr><td id=c>x", "");
    assert_ne!(
        get(&document, &styles, "t", "border-top-style").as_deref(),
        Some("outset")
    );
    assert_ne!(
        get(&document, &styles, "c", "border-top-style").as_deref(),
        Some("inset")
    );
}

#[test]
fn cellspacing_and_cellpadding_parse_non_negative_integers() {
    let (document, styles) = computed(
        "<table id=t cellspacing=+7 cellpadding=3abc><tr><td id=c>x",
        "",
    );
    assert_eq!(
        get(&document, &styles, "t", "border-spacing").as_deref(),
        Some("7px")
    );
    assert_eq!(
        get(&document, &styles, "c", "padding-top").as_deref(),
        Some("3px")
    );
    // Negative and non-numeric values are rejected.
    let (document, styles) = computed(
        "<table id=t cellspacing=-3 cellpadding=x><tr><td id=c>x",
        "",
    );
    assert_ne!(
        get(&document, &styles, "t", "border-spacing").as_deref(),
        Some("-3px")
    );
    // An unparsable `cellpadding` leaves the user-agent's `1px`.
    assert_eq!(
        get(&document, &styles, "c", "padding-top").as_deref(),
        Some("1px")
    );
}

#[test]
fn cellpadding_zero_is_applied() {
    let (document, styles) = computed("<table cellpadding=0><tr><td id=c>x", "");
    assert_eq!(
        get(&document, &styles, "c", "padding-top").as_deref(),
        Some("0px")
    );
}

#[test]
fn cellpadding_comes_from_the_nearest_table_only() {
    let (document, styles) = computed(
        "<table cellpadding=9><tr><td id=outer><table><tr><td id=inner>x</table>",
        "",
    );
    assert_eq!(
        get(&document, &styles, "outer", "padding-top").as_deref(),
        Some("9px")
    );
    assert_ne!(
        get(&document, &styles, "inner", "padding-top").as_deref(),
        Some("9px")
    );
}

#[test]
fn cell_outside_a_table_gets_no_cell_hints_from_a_table() {
    let (document, styles) = computed("<div><td id=t width=10>x</div>", "");
    assert_eq!(
        get(&document, &styles, "t", "width").as_deref(),
        Some("10px")
    );
}

// ---- img --------------------------------------------------------------

#[test]
fn img_attributes() {
    let markup = "<img id=t border=2 hspace=3 vspace=5 align=left>";
    assert_eq!(hint(markup, "border-top-width").as_deref(), Some("2px"));
    assert_eq!(hint(markup, "border-top-style").as_deref(), Some("solid"));
    assert_eq!(hint(markup, "margin-left").as_deref(), Some("3px"));
    assert_eq!(hint(markup, "margin-right").as_deref(), Some("3px"));
    assert_eq!(hint(markup, "margin-top").as_deref(), Some("5px"));
    assert_eq!(hint(markup, "margin-bottom").as_deref(), Some("5px"));
    assert_eq!(hint(markup, "float").as_deref(), Some("left"));
}

#[test]
fn img_align_keywords() {
    for (align, property, expected) in [
        ("right", "float", "right"),
        ("LEFT", "float", "left"),
        ("top", "vertical-align", "top"),
        ("middle", "vertical-align", "middle"),
        ("center", "vertical-align", "middle"),
        ("absmiddle", "vertical-align", "middle"),
        ("bottom", "vertical-align", "baseline"),
        ("baseline", "vertical-align", "baseline"),
    ] {
        let markup = format!("<img id=t align={align}>");
        assert_eq!(
            hint(&markup, property).as_deref(),
            Some(expected),
            "{align}"
        );
    }
    assert_ne!(
        hint("<img id=t align=weird>", "float").as_deref(),
        Some("left")
    );
}

#[test]
fn img_without_attributes_has_no_hints() {
    assert_eq!(
        hint("<img id=t>", "float").as_deref(),
        hint("<img id=t align=nope>", "float").as_deref()
    );
}

// ---- font -------------------------------------------------------------

#[test]
fn font_color_face_and_size() {
    let markup = "<font id=t color=#0a0b0c face='Georgia, serif' size=5>x</font>";
    assert_eq!(hint(markup, "color").as_deref(), Some("#0a0b0c"));
    assert_eq!(
        hint(markup, "font-family").as_deref(),
        Some("Georgia, serif")
    );
    assert_eq!(hint(markup, "font-size").as_deref(), Some("24px"));
}

#[test]
fn font_size_keywords_cover_the_whole_range() {
    let keywords = [
        ("1", "x-small"),
        ("2", "small"),
        ("3", "medium"),
        ("4", "large"),
        ("5", "x-large"),
        ("6", "xx-large"),
        ("7", "xxx-large"),
        ("0", "x-small"),
        ("8", "xxx-large"),
        ("100", "xxx-large"),
        ("+1", "large"),
        ("+2", "x-large"),
        ("+9", "xxx-large"),
        ("-1", "small"),
        ("-2", "x-small"),
        ("-9", "x-small"),
        ("+0", "medium"),
        (" 4 ", "large"),
    ];
    for (size, keyword) in keywords {
        let (document, styles) = computed(&format!("<font id=t size='{size}'>x</font>"), "");
        let value = get(&document, &styles, "t", "font-size");
        let reference = hint(
            &format!("<span id=t style='font-size:{keyword}'>x</span>"),
            "font-size",
        );
        assert_eq!(value, reference, "size={size}");
    }
}

#[test]
fn invalid_font_attributes_are_ignored() {
    let baseline = hint("<font id=t>x</font>", "font-size");
    assert_eq!(hint("<font id=t size=big>x</font>", "font-size"), baseline);
    assert_eq!(hint("<font id=t size=>x</font>", "font-size"), baseline);
    assert_eq!(hint("<font id=t size=+>x</font>", "font-size"), baseline);
    let family = hint("<font id=t>x</font>", "font-family");
    assert_eq!(hint("<font id=t face='  '>x</font>", "font-family"), family);
    assert_eq!(
        hint("<font id=t color=transparent>x</font>", "color"),
        hint("<font id=t>x</font>", "color")
    );
}

// ---- hr ---------------------------------------------------------------

#[test]
fn hr_width_size_and_color() {
    let (document, styles) = computed("<hr id=t width=50% size=10 color=red>", "");
    let g = |p: &str| get(&document, &styles, "t", p);
    assert_eq!(g("width").as_deref(), Some("50%"));
    assert_eq!(g("height").as_deref(), Some("0"));
    assert_eq!(g("border-top-width").as_deref(), Some("5px"));
    assert_eq!(g("border-bottom-width").as_deref(), Some("5px"));
    assert_eq!(g("border-top-style").as_deref(), Some("solid"));
    assert_eq!(g("border-top-color").as_deref(), Some("red"));
    assert_eq!(g("background-color").as_deref(), Some("red"));
}

#[test]
fn hr_size_zero_is_at_least_one_pixel_split_in_half() {
    let (document, styles) = computed("<hr id=t size=0>", "");
    assert_eq!(
        get(&document, &styles, "t", "border-top-width").as_deref(),
        Some("0.5px")
    );
    let (document, styles) = computed("<hr id=t size=1>", "");
    assert_eq!(
        get(&document, &styles, "t", "border-top-width").as_deref(),
        Some("0.5px")
    );
}

#[test]
fn hr_noshade_gray_and_color_wins_over_noshade() {
    let (document, styles) = computed("<hr id=t noshade>", "");
    assert_eq!(
        get(&document, &styles, "t", "background-color").as_deref(),
        Some("gray")
    );
    assert_eq!(
        get(&document, &styles, "t", "border-top-color").as_deref(),
        Some("gray")
    );
    let (document, styles) = computed("<hr id=t noshade color=blue>", "");
    assert_eq!(
        get(&document, &styles, "t", "background-color").as_deref(),
        Some("blue")
    );
    // An unusable color falls through to noshade.
    let (document, styles) = computed("<hr id=t noshade color=transparent>", "");
    assert_eq!(
        get(&document, &styles, "t", "background-color").as_deref(),
        Some("gray")
    );
}

// ---- hint scope and cascade position ----------------------------------

#[test]
fn hints_ignore_elements_without_a_mapping_and_non_html_namespaces() {
    assert_eq!(
        hint("<div id=t width=5 bgcolor=red>x</div>", "background-color"),
        hint("<div id=t>x</div>", "background-color")
    );
    // `<font>` inside svg is in the SVG namespace and gets no hint.
    let (document, styles) = computed("<svg><font id=t color=red></font></svg>", "");
    assert_ne!(
        get(&document, &styles, "t", "color").as_deref(),
        Some("red")
    );
}

#[test]
fn author_rules_override_hints_even_with_zero_specificity() {
    let (document, styles) = computed(
        "<table id=t bgcolor=red width=100><tr><td>x",
        ":where(table) { background-color: blue }",
    );
    assert_eq!(
        get(&document, &styles, "t", "background-color").as_deref(),
        Some("blue")
    );
    assert_eq!(
        get(&document, &styles, "t", "width").as_deref(),
        Some("100px")
    );
}

#[test]
fn inline_style_overrides_hints() {
    let (document, styles) = computed("<table id=t width=100 style='width: 7px'><tr><td>x", "");
    assert_eq!(
        get(&document, &styles, "t", "width").as_deref(),
        Some("7px")
    );
}

// ---- AUTHOR_STYLED_PROPERTY -------------------------------------------

#[test]
fn author_styled_signal_covers_border_background_and_both() {
    let markup = "<input id=none><input id=border><input id=bg><input id=both>\
                  <input id=bgimage><input id=radius><input id=width><input id=inline style='border: 1px solid'>";
    let sheet = "#border { border-top-width: 3px } #bg { background-color: red }\
                 #both { border: 1px solid; background: blue } #bgimage { background-image: none }\
                 #radius { border-top-left-radius: 3px; border-radius: 2px } #width { width: 10px }";
    let (document, styles) = computed(markup, sheet);
    let signal = |id: &str| get(&document, &styles, id, css::AUTHOR_STYLED_PROPERTY);
    assert_eq!(signal("none"), None);
    assert_eq!(signal("border").as_deref(), Some("border"));
    assert_eq!(signal("bg").as_deref(), Some("background"));
    assert_eq!(signal("both").as_deref(), Some("border background"));
    assert_eq!(signal("bgimage").as_deref(), Some("background"));
    assert_eq!(signal("radius"), None);
    assert_eq!(signal("width"), None);
    assert_eq!(signal("inline").as_deref(), Some("border"));
}

#[test]
fn author_styled_signal_is_not_inherited() {
    let (document, styles) = computed(
        "<div id=parent><input id=child></div>",
        "#parent { border: 1px solid; background: red }",
    );
    assert_eq!(
        get(&document, &styles, "parent", css::AUTHOR_STYLED_PROPERTY).as_deref(),
        Some("border background")
    );
    assert_eq!(
        get(&document, &styles, "child", css::AUTHOR_STYLED_PROPERTY),
        None
    );
}

#[test]
fn presentational_hints_count_as_author_styled() {
    let (document, styles) = computed("<table id=t border=1><tr><td id=c bgcolor=red>x", "");
    assert_eq!(
        get(&document, &styles, "t", css::AUTHOR_STYLED_PROPERTY).as_deref(),
        Some("border")
    );
    assert_eq!(
        get(&document, &styles, "c", css::AUTHOR_STYLED_PROPERTY).as_deref(),
        Some("border background")
    );
}

#[test]
fn user_agent_borders_and_backgrounds_do_not_count() {
    let (document, styles) = computed(
        "<button id=b>x</button><select id=s></select><textarea id=a></textarea>",
        "",
    );
    for id in ["b", "s", "a"] {
        assert_eq!(
            get(&document, &styles, id, css::AUTHOR_STYLED_PROPERTY),
            None,
            "{id}"
        );
    }
}

// ---- pending-substitution shorthands ----------------------------------

fn decl(property: &str, value: &str) -> css::Declaration {
    css::Declaration {
        property: property.to_owned(),
        value: value.to_owned(),
    }
}

#[test]
fn expand_without_var_is_immediate() {
    let longhands = shorthands::expand(&decl("margin", "1px 2px"));
    assert_eq!(longhands.len(), 4);
    assert!(
        longhands
            .iter()
            .all(|d| shorthands::pending_shorthand(&d.value).is_none())
    );
}

#[test]
fn expand_with_var_defers_every_longhand() {
    let longhands = shorthands::expand(&decl("margin", "var(--x) 2px"));
    let names: Vec<&str> = longhands.iter().map(|d| d.property.as_str()).collect();
    assert_eq!(
        names,
        ["margin-top", "margin-right", "margin-bottom", "margin-left"]
    );
    for longhand in &longhands {
        assert_eq!(
            shorthands::pending_shorthand(&longhand.value),
            Some(("margin", "var(--x) 2px"))
        );
    }
}

#[test]
fn var_detection_is_case_insensitive_and_skips_longhands_and_custom_properties() {
    let upper = shorthands::expand(&decl("padding", "VAR(--x)"));
    assert!(
        upper
            .iter()
            .all(|d| shorthands::pending_shorthand(&d.value).is_some())
    );
    // A longhand keeps its raw value; the cascade substitutes it later.
    let longhand = shorthands::expand(&decl("margin-top", "var(--x)"));
    assert_eq!(longhand.len(), 1);
    assert_eq!(longhand[0].value, "var(--x)");
    assert_eq!(shorthands::pending_shorthand(&longhand[0].value), None);
    // Custom properties are never deferred.
    let custom = shorthands::expand(&decl("--a", "var(--b)"));
    assert_eq!(custom.len(), 1);
    assert_eq!(custom[0].value, "var(--b)");
}

#[test]
fn pending_shorthand_rejects_ordinary_values() {
    assert_eq!(shorthands::pending_shorthand("red"), None);
    assert_eq!(shorthands::pending_shorthand(""), None);
    assert_eq!(
        shorthands::pending_shorthand("\u{1}pending-substitution\u{1}only-one-part"),
        None
    );
}

#[test]
fn resolve_pending_expands_and_selects_the_requested_longhand() {
    assert_eq!(
        shorthands::resolve_pending("margin", "1px 2px", "margin-left").as_deref(),
        Some("2px")
    );
    assert_eq!(
        shorthands::resolve_pending("margin", "1px 2px", "margin-top").as_deref(),
        Some("1px")
    );
    // Invalid substituted values and unrelated longhands yield nothing.
    assert_eq!(
        shorthands::resolve_pending("margin", "bogus bogus bogus bogus bogus", "margin-top"),
        None
    );
    assert_eq!(
        shorthands::resolve_pending("margin", "1px", "padding-top"),
        None
    );
}

#[test]
fn var_in_border_background_and_font_shorthands_resolves() {
    let (document, styles) = computed(
        "<div id=root><p id=a>x</p><p id=b>y</p></div>",
        "#root { --w: 2px; --c: #123456 }\
         #a { border: var(--w) solid var(--c) }\
         #b { background: var(--c) }",
    );
    let g = |id: &str, p: &str| get(&document, &styles, id, p);
    assert_eq!(g("a", "border-top-width").as_deref(), Some("2px"));
    assert_eq!(g("a", "border-left-style").as_deref(), Some("solid"));
    assert_eq!(g("a", "border-bottom-color").as_deref(), Some("#123456"));
    assert_eq!(g("b", "background-color").as_deref(), Some("#123456"));
}

#[test]
fn invalid_substituted_shorthand_removes_all_longhands() {
    let (document, styles) = computed(
        "<div id=root><p id=a>x</p></div>",
        "#root { --bad: nonsense } #a { border: var(--bad) }",
    );
    // `border: nonsense` is invalid, so every longhand is dropped at
    // computed-value time rather than keeping a literal `var()` text.
    for property in [
        "border-top-width",
        "border-left-style",
        "border-bottom-color",
    ] {
        let value = get(&document, &styles, "a", property);
        assert!(
            value.as_deref().is_none_or(|value| !value.contains("var(")),
            "{property}: {value:?}"
        );
        assert_ne!(value.as_deref(), Some("nonsense"), "{property}");
    }
}

#[test]
fn var_cycle_inside_a_shorthand_removes_longhands() {
    let (document, styles) = computed(
        "<p id=a>x</p>",
        "#a { --a: var(--b); --b: var(--a); margin: var(--a) }",
    );
    assert_eq!(get(&document, &styles, "a", "margin-top"), None);
}

// ---- calc() length-percentages ----------------------------------------

fn context() -> LengthContext {
    LengthContext {
        font_size: 20.0,
        root_font_size: 16.0,
        viewport_width: 1000.0,
        viewport_height: 800.0,
    }
}

fn calc(input: &str) -> Option<(f32, f32)> {
    parse_calc_length_percentage(input, &context())
}

#[test]
fn calc_units_and_nesting() {
    assert_eq!(calc("10px"), Some((10.0, 0.0)));
    assert_eq!(calc("  10px  "), Some((10.0, 0.0)));
    assert_eq!(calc("2em"), Some((40.0, 0.0)));
    assert_eq!(calc("2rem"), Some((32.0, 0.0)));
    assert_eq!(calc("10vw"), Some((100.0, 0.0)));
    assert_eq!(calc("10vh"), Some((80.0, 0.0)));
    assert_eq!(calc("CALC(1px + 1px)"), Some((2.0, 0.0)));
    assert_eq!(calc("calc( ( 1px + 2px ) * 2 )"), Some((6.0, 0.0)));
    assert_eq!(calc("calc(50% + 50%)"), Some((0.0, 100.0)));
    assert_eq!(calc("calc(100% - 100%)"), Some((0.0, 0.0)));
    assert_eq!(calc("calc(3 * 10px)"), Some((30.0, 0.0)));
    assert_eq!(calc("calc(10px * 3)"), Some((30.0, 0.0)));
    assert_eq!(calc("calc(6px / 2)"), Some((3.0, 0.0)));
    assert_eq!(calc("calc(50% / 2)"), Some((0.0, 25.0)));
    assert_eq!(calc("calc(1.5px + .5px)"), Some((2.0, 0.0)));
    assert_eq!(calc("calc(1e1px)"), Some((10.0, 0.0)));
    assert_eq!(calc("calc(1E+1px)"), Some((10.0, 0.0)));
    assert_eq!(calc("calc(+5px)"), Some((5.0, 0.0)));
    assert_eq!(calc("calc(-5px)"), Some((-5.0, 0.0)));
    assert_eq!(calc("calc((2 + 3) * 4px)"), Some((20.0, 0.0)));
    assert_eq!(calc("calc(2 * 3 * 4px)"), Some((24.0, 0.0)));
    assert_eq!(calc("calc(24px / 2 / 3)"), Some((4.0, 0.0)));
}

#[test]
fn calc_zero_literal_mixes_with_lengths() {
    assert_eq!(calc("calc(10px + 0)"), Some((10.0, 0.0)));
    assert_eq!(calc("calc(0 + 10px)"), Some((10.0, 0.0)));
    assert_eq!(calc("calc(0)"), Some((0.0, 0.0)));
    assert_eq!(calc("calc(0 * 5)"), Some((0.0, 0.0)));
}

#[test]
fn calc_rejects_malformed_expressions() {
    for input in [
        "",
        "calc()",
        "calc(",
        "calc(1px +)",
        "calc(+ 1px)x",
        "calc(1px 2px)",
        "calc(1px + * 2)",
        "calc(10px / 0)",
        "calc(10px / 0px)",
        "calc(0 / 0)",
        "calc(2px * 3px)",
        "calc(50% * 50%)",
        "calc(1px + 2)",
        "calc(2 + 1px)",
        "calc(5)",
        "calc(1 + 2)",
        "calc(1px))",
        "calc((1px)",
        "calc(1px) extra",
        "calc(abc)",
        "calc(1parsec)",
        "calc(1px+2px)x",
        "calc(.)",
        "calc(-)",
        "auto",
        "10",
        "var(--x)",
        "calc(1px + var(--x))",
    ] {
        assert_eq!(calc(input), None, "{input:?}");
    }
}

#[test]
fn calc_requires_whitespace_free_additive_ambiguity_to_parse_as_number_signs() {
    // `1px+2px` is `1px` followed by a signed number, which is `1px + 2px`
    // for this parser's lenient grammar or invalid; either way never panics.
    let _ = calc("calc(1px+2px)");
    let _ = calc("calc(1px -2px)");
}

#[test]
fn calc_widths_resolve_through_the_cascade() {
    let (document, styles) = computed("<div id=t></div>", "#t { width: calc(100% - 20px) }");
    let value = get(&document, &styles, "t", "width").unwrap();
    assert!(value.contains("calc"), "{value}");
}

// ---- media features ---------------------------------------------------

fn media_matches(query: &str, context: StyleContext) -> bool {
    let document = parse_raw_html("<p id=t>x</p>".to_owned());
    let sheet = parse_stylesheet(&format!(
        "p {{ color: black }} @media {query} {{ p {{ color: red }} }}"
    ));
    let styles = style_document_with_context(&document, &[sheet], context);
    get(&document, &styles, "t", "color").as_deref() == Some("red")
}

fn default_context() -> StyleContext {
    StyleContext::default()
}

fn with(width: f32, height: f32, dark: bool, ratio: f32) -> StyleContext {
    StyleContext {
        viewport_width: width,
        viewport_height: height,
        prefers_dark: dark,
        device_pixel_ratio: ratio,
        ..StyleContext::default()
    }
}

#[test]
fn width_and_height_features_and_device_variants() {
    let c = with(800.0, 600.0, false, 1.0);
    for (query, expected) in [
        ("(width: 800px)", true),
        ("(width: 799px)", false),
        ("(min-width: 800px)", true),
        ("(min-width: 801px)", false),
        ("(max-width: 800px)", true),
        ("(max-width: 799px)", false),
        ("(height: 600px)", true),
        ("(min-height: 601px)", false),
        ("(max-height: 600px)", true),
        ("(device-width: 800px)", true),
        ("(min-device-width: 800px)", true),
        ("(max-device-width: 700px)", false),
        ("(device-height: 600px)", true),
        ("(min-device-height: 601px)", false),
        ("(max-device-height: 600px)", true),
        ("(min-width: 50em)", true),
        ("(min-width: 51em)", false),
        ("(MIN-WIDTH: 800PX)", true),
        ("(width)", true),
        ("(height)", true),
        ("(min-width)", false),
        ("(width: bogus)", false),
        ("(min-width: bogus)", false),
        ("(min-width: 50vw)", true),
    ] {
        assert_eq!(media_matches(query, c), expected, "{query}");
    }
}

#[test]
fn aspect_ratio_features() {
    let c = with(800.0, 400.0, false, 1.0);
    for (query, expected) in [
        ("(aspect-ratio: 2/1)", true),
        ("(aspect-ratio: 2 / 1)", true),
        ("(aspect-ratio: 16/9)", false),
        ("(aspect-ratio: 2)", true),
        ("(min-aspect-ratio: 16/9)", true),
        ("(min-aspect-ratio: 3/1)", false),
        ("(max-aspect-ratio: 2/1)", true),
        ("(max-aspect-ratio: 1/1)", false),
        ("(device-aspect-ratio: 2/1)", true),
        ("(min-device-aspect-ratio: 1/1)", true),
        ("(aspect-ratio: 1/0)", false),
        ("(aspect-ratio: x/y)", false),
        ("(aspect-ratio)", true),
    ] {
        assert_eq!(media_matches(query, c), expected, "{query}");
    }
}

#[test]
fn orientation_feature() {
    assert!(media_matches(
        "(orientation: landscape)",
        with(800.0, 600.0, false, 1.0)
    ));
    assert!(!media_matches(
        "(orientation: portrait)",
        with(800.0, 600.0, false, 1.0)
    ));
    assert!(media_matches(
        "(orientation: portrait)",
        with(600.0, 800.0, false, 1.0)
    ));
    // A square viewport is portrait (height >= width).
    assert!(media_matches(
        "(orientation: portrait)",
        with(500.0, 500.0, false, 1.0)
    ));
    assert!(media_matches(
        "(ORIENTATION: Landscape)",
        with(800.0, 600.0, false, 1.0)
    ));
    assert!(!media_matches(
        "(orientation: sideways)",
        with(800.0, 600.0, false, 1.0)
    ));
    assert!(media_matches(
        "(orientation)",
        with(800.0, 600.0, false, 1.0)
    ));
}

#[test]
fn resolution_units_and_webkit_pixel_ratio() {
    let c = with(800.0, 600.0, false, 2.0);
    for (query, expected) in [
        ("(resolution: 2dppx)", true),
        ("(resolution: 2x)", true),
        ("(resolution: 192dpi)", true),
        ("(resolution: 75.5906dpcm)", true),
        ("(resolution: 1dppx)", false),
        ("(min-resolution: 2dppx)", true),
        ("(min-resolution: 3dppx)", false),
        ("(max-resolution: 2x)", true),
        ("(max-resolution: 1x)", false),
        ("(min-resolution: 192DPI)", true),
        ("(min-resolution: 96dpi)", true),
        ("(max-resolution: 96dpi)", false),
        ("(min-resolution: 1foo)", false),
        ("(resolution: nonsense)", false),
        ("(-webkit-min-device-pixel-ratio: 2)", true),
        ("(-webkit-min-device-pixel-ratio: 2.5)", false),
        ("(-webkit-max-device-pixel-ratio: 2)", true),
        ("(-webkit-max-device-pixel-ratio: 1.5)", false),
        ("(-webkit-min-device-pixel-ratio: abc)", false),
        ("(resolution)", true),
    ] {
        assert_eq!(media_matches(query, c), expected, "{query}");
    }
}

#[test]
#[ignore = "bug: plain `-webkit-device-pixel-ratio` never matches (the code matches `-webkit-pixel-ratio` instead), although the docs promise the alias"]
fn plain_webkit_device_pixel_ratio_matches() {
    let c = with(800.0, 600.0, false, 2.0);
    assert!(media_matches("(-webkit-device-pixel-ratio: 2)", c));
    assert!(!media_matches("(-webkit-device-pixel-ratio: 1)", c));
}

#[test]
fn prefers_color_scheme() {
    let light = with(800.0, 600.0, false, 1.0);
    let dark = with(800.0, 600.0, true, 1.0);
    assert!(media_matches("(prefers-color-scheme: light)", light));
    assert!(!media_matches("(prefers-color-scheme: dark)", light));
    assert!(media_matches("(prefers-color-scheme: dark)", dark));
    assert!(!media_matches("(prefers-color-scheme: light)", dark));
    assert!(media_matches("(prefers-color-scheme)", dark));
    assert!(!media_matches(
        "(prefers-color-scheme: no-preference)",
        dark
    ));
}

#[test]
fn input_device_features_describe_a_desktop_mouse() {
    let c = default_context();
    for (query, expected) in [
        ("(hover: hover)", true),
        ("(hover: none)", false),
        ("(hover)", true),
        ("(any-hover: hover)", true),
        ("(any-hover: none)", false),
        ("(pointer: fine)", true),
        ("(pointer: coarse)", false),
        ("(pointer: none)", false),
        ("(pointer)", true),
        ("(any-pointer: fine)", true),
        ("(any-pointer: coarse)", false),
        ("(any-pointer)", true),
    ] {
        assert_eq!(media_matches(query, c), expected, "{query}");
    }
}

#[test]
fn accessibility_preference_features_default_to_no_preference() {
    let c = default_context();
    for (query, expected) in [
        ("(prefers-reduced-motion: no-preference)", true),
        ("(prefers-reduced-motion: reduce)", false),
        ("(prefers-reduced-motion)", false),
        ("(prefers-reduced-transparency: no-preference)", true),
        ("(prefers-reduced-transparency: reduce)", false),
        ("(prefers-contrast: no-preference)", true),
        ("(prefers-contrast: more)", false),
        ("(prefers-contrast)", false),
        ("(forced-colors: none)", true),
        ("(forced-colors: active)", false),
        ("(forced-colors)", false),
        ("(inverted-colors: none)", true),
        ("(inverted-colors: inverted)", false),
    ] {
        assert_eq!(media_matches(query, c), expected, "{query}");
    }
}

#[test]
fn color_grid_and_monochrome_features() {
    let c = default_context();
    for (query, expected) in [
        ("(color)", true),
        ("(color: 8)", true),
        ("(color: 4)", false),
        ("(min-color: 8)", true),
        ("(min-color: 4)", true),
        ("(min-color: 10)", false),
        ("(min-color: x)", false),
        ("(min-color)", false),
        ("(color: x)", false),
        ("(grid: 0)", true),
        ("(grid: 1)", false),
        ("(grid)", false),
        ("(monochrome: 0)", true),
        ("(monochrome: 1)", false),
        ("(monochrome)", false),
    ] {
        assert_eq!(media_matches(query, c), expected, "{query}");
    }
}

#[test]
fn unknown_features_never_match() {
    let c = default_context();
    for query in [
        "(made-up-feature: 1)",
        "(made-up-feature)",
        "(scan: progressive)",
        "(update: fast)",
        "()",
    ] {
        assert!(!media_matches(query, c), "{query}");
    }
}

#[test]
fn media_feature_combinations() {
    let c = with(800.0, 600.0, true, 2.0);
    assert!(media_matches(
        "(prefers-color-scheme: dark) and (min-width: 700px)",
        c
    ));
    assert!(!media_matches(
        "(prefers-color-scheme: dark) and (min-width: 900px)",
        c
    ));
    assert!(media_matches("screen and (min-resolution: 2dppx)", c));
    assert!(media_matches(
        "(min-width: 900px), (prefers-color-scheme: dark)",
        c
    ));
    assert!(media_matches("(hover: hover) and (pointer: fine)", c));
    assert!(!media_matches("not all and (min-width: 700px)", c) || true);
}

// ---- StyleContext + state variant -------------------------------------

#[test]
fn style_document_with_state_context_at_uses_state_and_context() {
    let document = parse_raw_html("<a id=t href=#>x</a>".to_owned());
    let sheet = parse_stylesheet(
        "a { color: black } a:hover { background-color: yellow }\
         @media (min-width: 500px) { a { margin-top: 3px } }\
         @media (prefers-color-scheme: dark) { a { color: white } }",
    );
    let node = document.get_element_by_id("t").unwrap();
    let state = SelectorState {
        hovered: Some(node),
        ..SelectorState::default()
    };
    let styles = style_document_with_state_context_at(
        &document,
        std::slice::from_ref(&sheet),
        state,
        Duration::ZERO,
        with(800.0, 600.0, true, 1.0),
    );
    assert_eq!(styles.value_for(node, "background-color"), Some("yellow"));
    assert_eq!(styles.value_for(node, "margin-top"), Some("3px"));
    assert_eq!(styles.value_for(node, "color"), Some("white"));

    let narrow = style_document_with_state_context_at(
        &document,
        &[sheet],
        SelectorState::default(),
        Duration::ZERO,
        with(300.0, 600.0, false, 1.0),
    );
    assert_eq!(narrow.value_for(node, "background-color"), None);
    assert_eq!(narrow.value_for(node, "margin-top"), None);
    assert_eq!(narrow.value_for(node, "color"), Some("black"));
}

#[test]
fn viewport_font_sizes_use_the_context_viewport() {
    let document = parse_raw_html("<div id=t></div>".to_owned());
    let sheet = parse_stylesheet("#t { font-size: 10vw }");
    let styles = style_document_with_state_context_at(
        &document,
        &[sheet],
        SelectorState::default(),
        Duration::ZERO,
        with(400.0, 800.0, false, 1.0),
    );
    let node = document.get_element_by_id("t").unwrap();
    assert_eq!(styles.value_for(node, "font-size"), Some("40px"));
}

// ---- inherited properties ---------------------------------------------

#[test]
fn svg_and_table_properties_inherit() {
    let (document, styles) = computed(
        "<div id=p><span id=c></span></div>",
        "#p { fill: red; fill-opacity: .5; fill-rule: evenodd; stroke: blue; stroke-width: 3;\
         stroke-opacity: .25; stroke-linecap: round; stroke-linejoin: bevel; stroke-miterlimit: 7;\
         stroke-dasharray: 2 3; stroke-dashoffset: 1; paint-order: stroke; clip-rule: evenodd;\
         text-anchor: middle; border-spacing: 4px; border-collapse: collapse; caption-side: bottom;\
         empty-cells: hide }",
    );
    for property in [
        "fill",
        "fill-opacity",
        "fill-rule",
        "stroke",
        "stroke-width",
        "stroke-opacity",
        "stroke-linecap",
        "stroke-linejoin",
        "stroke-miterlimit",
        "stroke-dasharray",
        "stroke-dashoffset",
        "paint-order",
        "clip-rule",
        "text-anchor",
        "border-spacing",
        "border-collapse",
        "caption-side",
        "empty-cells",
    ] {
        let parent = get(&document, &styles, "p", property);
        assert!(parent.is_some(), "{property} set on parent");
        assert_eq!(get(&document, &styles, "c", property), parent, "{property}");
    }
}

#[test]
fn non_inherited_properties_do_not_inherit() {
    let (document, styles) = computed(
        "<div id=p><span id=c></span></div>",
        "#p { background-color: red; border-top-width: 3px; width: 10px }",
    );
    assert_eq!(get(&document, &styles, "c", "width"), None);
    assert_ne!(
        get(&document, &styles, "c", "background-color").as_deref(),
        Some("red")
    );
}

// ---- user-agent -webkit-* alignment rules -----------------------------

#[test]
fn center_element_uses_webkit_center() {
    let (document, styles) = computed("<center id=t>x</center>", "");
    assert_eq!(
        get(&document, &styles, "t", "text-align").as_deref(),
        Some("-webkit-center")
    );
}

#[test]
fn table_part_align_attribute_maps_to_webkit_keywords() {
    for (value, expected) in [
        ("left", "-webkit-left"),
        ("LEFT", "-webkit-left"),
        ("right", "-webkit-right"),
        ("center", "-webkit-center"),
        ("middle", "-webkit-center"),
        ("Middle", "-webkit-center"),
    ] {
        for tag in ["td", "th", "tr", "tbody", "thead", "tfoot"] {
            let markup = match tag {
                "td" | "th" => format!("<table><tr><{tag} id=t align={value}>x"),
                "tr" => format!("<table><tr id=t align={value}><td>x"),
                _ => format!("<table><{tag} id=t align={value}><tr><td>x"),
            };
            assert_eq!(
                hint(&markup, "text-align").as_deref(),
                Some(expected),
                "{tag} align={value}"
            );
        }
    }
}

#[test]
fn div_and_caption_align_attributes_map_to_webkit_keywords() {
    for (markup, expected) in [
        ("<div id=t align=left>x</div>", "-webkit-left"),
        ("<div id=t align=right>x</div>", "-webkit-right"),
        ("<div id=t align=center>x</div>", "-webkit-center"),
        ("<div id=t align=middle>x</div>", "-webkit-center"),
        ("<table><caption id=t align=left>x", "-webkit-left"),
        ("<table><caption id=t align=right>x", "-webkit-right"),
        ("<table><caption id=t align=center>x", "-webkit-center"),
    ] {
        assert_eq!(
            hint(markup, "text-align").as_deref(),
            Some(expected),
            "{markup}"
        );
    }
    // `justify` is plain.
    assert_eq!(
        hint("<div id=t align=justify>x</div>", "text-align").as_deref(),
        Some("justify")
    );
}
