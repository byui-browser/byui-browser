//! Coverage for table layout, legacy block alignment, flex sizing and
//! alignment, atomic inline `vertical-align`, `calc()` sizes, intrinsic size
//! clamping, and cell spans, all through the public layout API.
//!
//! The test font is fixed-pitch: at 16px every character advances 8px and
//! `line-height: normal` is 19.2px.

use html::{HTMLDocument, NodeID};

use layout::{
    FontMetrics, LayoutBox, LayoutTree, LineFragment, Size, VerticalMetrics, layout_document,
};

struct TestFont;

impl FontMetrics for TestFont {
    fn advance(&self, _character: char, font_size: f32) -> f32 {
        font_size / 2.0
    }

    fn vertical_metrics(&self, font_size: f32) -> VerticalMetrics {
        VerticalMetrics {
            ascent: font_size * 0.8,
            descent: font_size * 0.2,
            line_gap: font_size * 0.2,
        }
    }
}

const LINE: f32 = 19.2;

fn lay_out(html: &str, css: &str, width: f32) -> (HTMLDocument, LayoutTree) {
    let document = html::parse_raw_html(html);
    let styles = css::style_document(&document, &[css::parse_stylesheet(css)]);
    let tree = layout_document(
        &document,
        &styles,
        Size {
            width,
            height: 600.0,
        },
        &TestFont,
    );
    (document, tree)
}

fn find(layout_box: &LayoutBox, node: NodeID) -> Option<&LayoutBox> {
    if layout_box.node == Some(node) {
        return Some(layout_box);
    }
    let atomics = layout_box
        .lines
        .iter()
        .flat_map(|line| &line.fragments)
        .filter_map(|fragment| match fragment {
            LineFragment::Atomic(atomic) => Some(atomic),
            _ => None,
        });
    layout_box
        .children
        .iter()
        .chain(atomics)
        .find_map(|child| find(child, node))
}

struct Page {
    document: HTMLDocument,
    tree: LayoutTree,
}

impl Page {
    fn new(html: &str, css: &str, width: f32) -> Self {
        let (document, tree) = lay_out(html, css, width);
        Self { document, tree }
    }

    fn rect(&self, name: &str) -> layout::Rect {
        let node = self.document.get_element_by_id(name).expect("id exists");
        find(&self.tree.root, node)
            .unwrap_or_else(|| panic!("{name} has no box"))
            .rect
    }

    fn has_box(&self, name: &str) -> bool {
        let node = self.document.get_element_by_id(name).expect("id exists");
        find(&self.tree.root, node).is_some()
    }

    fn layout_box(&self, name: &str) -> &LayoutBox {
        let node = self.document.get_element_by_id(name).expect("id exists");
        find(&self.tree.root, node).unwrap_or_else(|| panic!("{name} has no box"))
    }
}

fn close(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 0.02,
        "expected {expected}, got {actual}"
    );
}

const RESET: &str = "body { margin: 0 } table { border-spacing: 0 } td, th { padding: 0 }";

fn table_page(markup: &str, extra_css: &str) -> Page {
    Page::new(markup, &format!("{RESET} {extra_css}"), 800.0)
}

// ---- anonymous box wrapping -------------------------------------------

#[test]
fn cell_in_table_without_row_gets_anonymous_row_and_group() {
    let page = Page::new(
        "<div id=t style='display:table'>\
         <div id=a style='display:table-cell'>A</div>\
         <div id=b style='display:table-cell'>B</div></div>",
        RESET,
        800.0,
    );
    close(page.rect("a").y, page.rect("b").y);
    close(page.rect("b").x - page.rect("a").x, page.rect("a").width);
}

#[test]
fn cell_directly_in_a_row_group_gets_an_anonymous_row() {
    let page = Page::new(
        "<div id=t style='display:table'><div style='display:table-row-group'>\
         <div id=a style='display:table-cell'>A</div>\
         <div id=b style='display:table-cell'>B</div></div></div>",
        RESET,
        800.0,
    );
    close(page.rect("a").y, page.rect("b").y);
    assert!(page.rect("b").x > page.rect("a").x);
}

#[test]
fn non_cell_content_in_a_row_gets_an_anonymous_cell() {
    let page = Page::new(
        "<div style='display:table'><div style='display:table-row'>\
         <div id=plain>plain</div><div id=c style='display:table-cell'>C</div></div></div>",
        RESET,
        800.0,
    );
    // The plain block becomes the content of an anonymous first cell.
    assert!(page.rect("plain").x < page.rect("c").x);
    close(page.rect("plain").y, page.rect("c").y);
}

#[test]
fn loose_blocks_between_rows_share_anonymous_rows() {
    let page = Page::new(
        "<div style='display:table'>\
         <div id=a>A</div><div id=b>B</div>\
         <div id=row style='display:table-row'><div id=c style='display:table-cell'>C</div></div>\
         <div id=d>D</div></div>",
        RESET,
        800.0,
    );
    // `a` and `b` share one anonymous row and cell, so they stack.
    assert!(page.rect("b").y > page.rect("a").y);
    // `c` is in a later row, `d` in a still later one.
    assert!(page.rect("c").y >= page.rect("b").y);
    assert!(page.rect("d").y > page.rect("c").y);
}

#[test]
fn text_directly_in_a_table_is_wrapped_in_an_anonymous_cell() {
    let page = Page::new("<div id=t style='display:table'>hello</div>", RESET, 800.0);
    close(page.rect("t").width, 40.0);
    close(page.rect("t").height, LINE);
}

#[test]
fn text_beside_rows_in_a_table_is_wrapped() {
    let page = Page::new(
        "<div id=t style='display:table'>text<div id=r style='display:table-row'>\
         <div id=c style='display:table-cell'>C</div></div></div>",
        RESET,
        800.0,
    );
    assert!(page.rect("t").height >= 2.0 * LINE - 0.1);
}

#[test]
fn empty_table_has_no_height_and_zero_width() {
    let page = table_page("<table id=t></table><p id=after style='margin:0'>x</p>", "");
    close(page.rect("t").height, 0.0);
    close(page.rect("t").width, 0.0);
    close(page.rect("after").y, page.rect("t").y);
}

#[test]
fn table_with_only_empty_row_still_has_spacing_height() {
    let page = Page::new(
        "<table id=t style='border-spacing: 5px'><tr><td></td></tr></table>",
        "body { margin: 0 } td { padding: 0 }",
        800.0,
    );
    close(page.rect("t").width, 10.0);
    close(page.rect("t").height, 10.0);
}

#[test]
fn colgroup_and_col_boxes_generate_no_geometry() {
    let page = table_page(
        "<table id=t><colgroup><col span=2></colgroup><tr><td id=a>A</td><td id=b>B</td></tr></table>",
        "",
    );
    close(page.rect("a").x, 0.0);
    close(page.rect("b").x, 8.0);
}

// ---- header/footer ordering and captions ------------------------------

#[test]
fn only_the_first_header_and_footer_are_moved() {
    let page = table_page(
        "<table><tbody><tr><td id=b1>1</td></tr></tbody>\
         <tfoot><tr><td id=f1>f1</td></tr></tfoot>\
         <tfoot><tr><td id=f2>f2</td></tr></tfoot>\
         <thead><tr><td id=h1>h1</td></tr></thead>\
         <thead><tr><td id=h2>h2</td></tr></thead></table>",
        "",
    );
    let y = |name| page.rect(name).y;
    assert!(y("h1") < y("b1"));
    // A second header stays where it is in document order among the bodies.
    assert!(y("b1") < y("h2") || y("b1") < y("f2"));
    assert!(y("f1") > y("b1"));
}

#[test]
fn bottom_caption_is_placed_after_the_rows() {
    let page = table_page(
        "<table id=t><caption id=cap style='caption-side: bottom'>Cap</caption>\
         <tr><td id=a>A</td></tr></table>",
        "",
    );
    close(page.rect("a").y, 0.0);
    close(page.rect("cap").y, LINE);
    close(page.rect("t").height, 2.0 * LINE);
}

#[test]
fn top_and_bottom_captions_can_coexist_in_document_order() {
    let page = table_page(
        "<table id=t><caption id=c1>One</caption>\
         <caption id=c2 style='caption-side: bottom'>Two</caption>\
         <caption id=c3>Three</caption><tr><td id=a>A</td></tr></table>",
        "",
    );
    close(page.rect("c1").y, 0.0);
    close(page.rect("c3").y, LINE);
    close(page.rect("a").y, 2.0 * LINE);
    close(page.rect("c2").y, 3.0 * LINE);
}

#[test]
fn caption_never_makes_a_table_narrower_than_its_longest_word() {
    let page = table_page(
        "<table id=t><caption id=cap>a long caption here</caption><tr><td>A</td></tr></table>",
        "",
    );
    assert!(page.rect("t").width >= 7.0 * 8.0 - 0.01);
}

#[test]
fn caption_margins_are_respected() {
    let page = table_page(
        "<table id=t><caption id=cap style='margin: 5px 0'>Cap</caption><tr><td id=a>A</td></tr></table>",
        "",
    );
    close(page.rect("cap").y, 5.0);
    close(page.rect("a").y, LINE + 10.0);
}

// ---- column width distribution ----------------------------------------

#[test]
fn auto_columns_share_extra_width_by_max_content() {
    let page = table_page(
        "<table id=t style='width: 400px'><tr><td id=a>AAAAAAAA</td><td id=b>BBBBBBBBBBBBBBBB</td></tr></table>",
        "",
    );
    // 64 and 128 wide, 208 extra split 1:2.
    close(page.rect("a").width, 64.0 + 208.0 / 3.0);
    close(page.rect("b").width, 128.0 + 208.0 * 2.0 / 3.0);
    close(page.rect("t").width, 400.0);
}

#[test]
fn fixed_width_columns_keep_their_width_while_auto_columns_grow() {
    let page = table_page(
        "<table style='width: 300px'><tr><td id=a style='width:100px'>A</td><td id=b>B</td></tr></table>",
        "",
    );
    close(page.rect("a").width, 100.0);
    close(page.rect("b").width, 200.0);
}

#[test]
fn only_fixed_columns_grow_proportionally() {
    let page = table_page(
        "<table style='width: 400px'><tr><td id=a style='width:100px'>A</td><td id=b style='width:300px'>B</td></tr></table>",
        "",
    );
    close(page.rect("a").width, 100.0);
    close(page.rect("b").width, 300.0);
    let page = table_page(
        "<table style='width: 800px'><tr><td id=a style='width:100px'>A</td><td id=b style='width:300px'>B</td></tr></table>",
        "",
    );
    close(page.rect("a").width, 200.0);
    close(page.rect("b").width, 600.0);
}

#[test]
fn percentage_columns_take_their_share_of_the_table() {
    let page = table_page(
        "<table style='width: 400px'><tr><td id=a style='width:25%'>A</td><td id=b style='width:75%'>B</td></tr></table>",
        "",
    );
    close(page.rect("a").width, 100.0);
    close(page.rect("b").width, 300.0);
}

#[test]
fn percentage_columns_beyond_one_hundred_are_limited() {
    let page = table_page(
        "<table style='width: 400px'><tr><td id=a style='width:80%'>A</td><td id=b style='width:80%'>B</td></tr></table>",
        "",
    );
    let total = page.rect("a").width + page.rect("b").width;
    close(total, 400.0);
}

#[test]
fn percentage_and_auto_columns_mix() {
    let page = table_page(
        "<table style='width: 400px'><tr><td id=a style='width:50%'>A</td><td id=b>BBBB</td></tr></table>",
        "",
    );
    close(page.rect("a").width, 200.0);
    close(page.rect("b").width, 200.0);
}

#[test]
fn auto_width_table_with_percentage_column_grows_to_fit_it() {
    let page = table_page(
        "<table id=t><tr><td id=a style='width:50%'>AAAA</td><td id=b>BB</td></tr></table>",
        "",
    );
    // `a` needs 32px and is half the table, so the table is 64px wide.
    close(page.rect("t").width, 64.0);
    close(page.rect("a").width, 32.0);
    close(page.rect("b").width, 32.0);
}

#[test]
fn percentages_that_fill_the_table_leave_auto_columns_their_max() {
    let page = table_page(
        "<table id=t><tr><td id=a style='width:100%'>AA</td><td id=b>BBBB</td></tr></table>",
        "",
    );
    assert!(page.rect("t").width >= 16.0 + 32.0 - 0.1);
    close(page.rect("b").width, 32.0);
}

#[test]
fn table_is_limited_to_the_available_width_but_not_below_min_content() {
    let page = table_page(
        "<table id=t><tr><td id=a>aaaa bbbb cccc dddd</td></tr></table>",
        "",
    );
    close(page.rect("t").width, 19.0 * 8.0);
    let narrow = Page::new(
        "<div style='width: 100px'><table id=t><tr><td id=a>aaaa bbbb cccc dddd</td></tr></table></div>",
        RESET,
        800.0,
    );
    close(narrow.rect("t").width, 100.0);
    assert!(narrow.rect("a").height > LINE * 1.5);
    let min = Page::new(
        "<div style='width: 10px'><table id=t><tr><td id=a>abcdefgh ijklm</td></tr></table></div>",
        RESET,
        800.0,
    );
    // The widest word cannot break, so the table keeps its min-content width.
    close(min.rect("t").width, 64.0);
}

#[test]
fn nowrap_cells_never_wrap_even_when_narrow() {
    let page = Page::new(
        "<div style='width: 20px'><table id=t><tr><td id=a nowrap>aaaa bbbb</td></tr></table></div>",
        RESET,
        800.0,
    );
    close(page.rect("t").width, 72.0);
    close(page.rect("a").height, LINE);
}

#[test]
fn cell_padding_and_borders_add_to_the_column_width() {
    let page = Page::new(
        "<table id=t><tr><td id=a style='padding: 3px 5px; border: 2px solid red'>AA</td></tr></table>",
        "body { margin: 0 } table { border-spacing: 0 }",
        800.0,
    );
    close(page.rect("a").width, 16.0 + 10.0 + 4.0);
    close(page.rect("a").height, LINE + 6.0 + 4.0);
}

#[test]
fn border_spacing_adds_gaps_between_and_around_columns() {
    let page = Page::new(
        "<table id=t style='border-spacing: 4px 6px'><tr><td id=a>A</td><td id=b>B</td></tr><tr><td id=c>C</td></tr></table>",
        "body { margin: 0 } td { padding: 0 }",
        800.0,
    );
    close(page.rect("a").x, 4.0);
    close(page.rect("b").x, 16.0);
    close(page.rect("t").width, 4.0 * 3.0 + 16.0);
    close(page.rect("a").y, 6.0);
    close(page.rect("c").y, 6.0 + LINE + 6.0);
    close(page.rect("t").height, 6.0 * 3.0 + 2.0 * LINE);
}

#[test]
fn spanning_cell_only_widens_columns_by_what_they_lack() {
    let page = table_page(
        "<table><tr><td id=a>AAAAAAAA</td><td id=b>BBBBBBBB</td></tr>\
         <tr><td id=c colspan=2>CC</td></tr></table>",
        "",
    );
    // The two-character spanning cell fits in the 128px already needed.
    close(page.rect("a").width, 64.0);
    close(page.rect("b").width, 64.0);
    close(page.rect("c").width, 128.0);
}

#[test]
fn spanning_cell_wider_than_its_columns_distributes_by_weight() {
    let page = table_page(
        "<table><tr><td id=a>AA</td><td id=b>BBBBBB</td></tr>\
         <tr><td id=c colspan=2>CCCCCCCCCCCCCCCC</td></tr></table>",
        "",
    );
    // 128 needed, 64 available (16 + 48); 64 extra split 1:3.
    close(page.rect("a").width, 16.0 + 16.0);
    close(page.rect("b").width, 48.0 + 48.0);
    close(page.rect("c").width, 128.0);
}

#[test]
fn spanning_cell_with_zero_weight_columns_splits_equally() {
    let page = table_page(
        "<table><tr><td id=a></td><td id=b></td></tr>\
         <tr><td id=c colspan=2>CCCCCCCC</td></tr></table>",
        "",
    );
    close(page.rect("a").width, 32.0);
    close(page.rect("b").width, 32.0);
}

#[test]
fn colspan_includes_inner_spacing() {
    let page = Page::new(
        "<table style='border-spacing: 10px'><tr><td id=a>A</td><td id=b>B</td></tr>\
         <tr><td id=c colspan=2>C</td></tr></table>",
        "body { margin: 0 } td { padding: 0 }",
        800.0,
    );
    close(page.rect("c").width, 8.0 + 10.0 + 8.0);
}

#[test]
fn colspan_is_clamped_and_invalid_values_span_one() {
    let page = table_page(
        "<table><tr><td id=a colspan=0>A</td><td id=b colspan=abc>B</td>\
         <td id=c colspan=-3>C</td><td id=d colspan=' +2x'>D</td><td id=e>E</td></tr></table>",
        "",
    );
    close(page.rect("a").width, 8.0);
    close(page.rect("b").width, 8.0);
    close(page.rect("c").width, 8.0);
    // `+2x` parses as 2: the cell spans two columns, leaving `e` after it.
    close(page.rect("d").x, page.rect("c").x + 8.0);
    close(page.rect("e").x, page.rect("d").x + page.rect("d").width);
}

#[test]
fn very_large_colspan_is_clamped_to_one_thousand_columns() {
    let page = table_page(
        "<table><tr><td id=a colspan=99999>A</td></tr><tr><td id=b>B</td></tr></table>",
        "",
    );
    close(page.rect("a").width, 8.0);
}

#[test]
fn rowspan_spans_following_rows_and_pushes_later_cells_aside() {
    let page = table_page(
        "<table><tr><td id=a rowspan=2>A</td><td id=b>B</td></tr>\
         <tr><td id=c>C</td></tr></table>",
        "",
    );
    close(page.rect("a").height, 2.0 * LINE);
    close(page.rect("c").x, page.rect("b").x);
    close(page.rect("c").y, LINE);
}

#[test]
fn rowspan_is_clamped_to_the_row_group() {
    let page = table_page(
        "<table><tbody><tr><td id=a rowspan=5>A</td></tr></tbody>\
         <tbody><tr><td id=b>B</td></tr></tbody></table>",
        "",
    );
    close(page.rect("a").height, LINE);
    // `b` is in the second group, in column 0, below the first row.
    close(page.rect("b").x, 0.0);
    close(page.rect("b").y, LINE);
}

#[test]
fn rowspan_zero_and_garbage_span_one() {
    let page = table_page(
        "<table><tr><td id=a rowspan=0>A</td><td id=b rowspan=x>B</td></tr><tr><td id=c>C</td></tr></table>",
        "",
    );
    close(page.rect("a").height, LINE);
    close(page.rect("b").height, LINE);
    close(page.rect("c").x, 0.0);
}

#[test]
fn tall_rowspan_cell_grows_the_last_spanned_row() {
    let page = table_page(
        "<table><tr><td id=a rowspan=2>1<br>2<br>3<br>4</td><td id=b>B</td></tr>\
         <tr><td id=c>C</td></tr></table>",
        "",
    );
    close(page.rect("a").height, 4.0 * LINE);
    close(page.rect("b").height, LINE);
    close(page.rect("c").y, LINE);
    close(page.rect("c").height, 3.0 * LINE);
}

#[test]
fn rowspan_slot_blocks_columns_in_later_rows_of_the_same_group() {
    let page = table_page(
        "<table><tr><td id=a rowspan=2>A</td><td id=b>B</td></tr>\
         <tr><td id=c>C</td><td id=d>D</td></tr></table>",
        "",
    );
    // Row 2's first cell lands in column 1 because column 0 is taken.
    close(page.rect("c").x, 8.0);
    close(page.rect("d").x, 16.0);
}

#[test]
fn row_height_attribute_sets_a_minimum() {
    let page = table_page(
        "<table><tr style='height: 50px'><td id=a>A</td></tr><tr><td id=b>B</td></tr></table>",
        "",
    );
    close(page.rect("a").height, 50.0);
    close(page.rect("b").y, 50.0);
}

#[test]
fn cell_vertical_align_variants() {
    let page = table_page(
        "<table><tr>\
         <td id=tall>1<br>2<br>3</td>\
         <td id=top style='vertical-align:top'>T</td>\
         <td id=mid style='vertical-align:middle'>M</td>\
         <td id=bot style='vertical-align:bottom'>B</td>\
         <td id=base style='vertical-align:baseline'>X</td>\
         <td id=tt style='vertical-align:text-top'>Y</td>\
         <td id=tb style='vertical-align:text-bottom'>Z</td></tr></table>",
        "",
    );
    let line_y = |name: &str| page.layout_box(name).lines[0].rect.y;
    close(line_y("top"), 0.0);
    close(line_y("mid"), LINE);
    close(line_y("bot"), 2.0 * LINE);
    // Baseline, text-top, and text-bottom align to the top.
    close(line_y("base"), 0.0);
    close(line_y("tt"), 0.0);
    close(line_y("tb"), 0.0);
}

#[test]
fn rows_and_groups_get_their_own_fragments() {
    let page = table_page(
        "<table id=t><thead id=h><tr id=r1><td>H</td></tr></thead><tbody id=b><tr id=r2><td>B</td></tr></tbody></table>",
        "#h { background: red } #r2 { background: blue }",
    );
    close(page.rect("h").height, LINE);
    close(page.rect("r1").y, 0.0);
    close(page.rect("b").y, LINE);
    close(page.rect("r2").y, LINE);
    close(page.rect("r2").width, page.rect("t").width);
}

#[test]
fn cells_have_no_margins() {
    let page = table_page(
        "<table><tr><td id=a style='margin: 20px'>A</td><td id=b>B</td></tr></table>",
        "",
    );
    close(page.rect("a").x, 0.0);
    close(page.rect("a").y, 0.0);
    close(page.rect("b").x, 8.0);
}

#[test]
fn collapsed_border_tables_ignore_border_spacing() {
    let page = Page::new(
        "<table id=t style='border-collapse: collapse; border-spacing: 20px'><tr><td id=a>A</td><td id=b>B</td></tr></table>",
        "body { margin: 0 } td { padding: 0 }",
        800.0,
    );
    close(page.rect("a").x, 0.0);
    close(page.rect("b").x, 8.0);
    close(page.rect("t").width, 16.0);
}

#[test]
fn border_spacing_one_and_two_value_forms() {
    let page = Page::new(
        "<table id=t style='border-spacing: 7px'><tr><td id=a>A</td></tr></table>",
        "body { margin: 0 } td { padding: 0 }",
        800.0,
    );
    close(page.rect("a").x, 7.0);
    close(page.rect("a").y, 7.0);
    let page = Page::new(
        "<table id=t style='border-spacing: 3px 9px'><tr><td id=a>A</td></tr></table>",
        "body { margin: 0 } td { padding: 0 }",
        800.0,
    );
    close(page.rect("a").x, 3.0);
    close(page.rect("a").y, 9.0);
    let page = Page::new(
        "<table id=t style='border-spacing: 0 0'><tr><td id=a>A</td></tr></table>",
        "body { margin: 0 } td { padding: 0 }",
        800.0,
    );
    close(page.rect("a").x, 0.0);
}

#[test]
fn border_spacing_inherits_into_nested_tables() {
    let page = Page::new(
        "<table style='border-spacing: 6px'><tr><td><table id=inner><tr><td id=a>A</td></tr></table></td></tr></table>",
        "body { margin: 0 } td { padding: 0 } table table { border-spacing: inherit }",
        800.0,
    );
    close(page.rect("a").x - page.rect("inner").x, 6.0);
}

#[test]
fn invalid_border_spacing_falls_back_to_the_user_agent_value() {
    for value in ["-5px", "1px 2px 3px", "abc"] {
        let page = Page::new(
            &format!(
                "<table id=t style='border-spacing: {value}'><tr><td id=a>A</td></tr></table>"
            ),
            "body { margin: 0 } td { padding: 0 }",
            800.0,
        );
        close(page.rect("a").x, 2.0);
    }
}

#[test]
fn inline_table_flows_inline_and_shrinks() {
    let page = Page::new(
        "<div>before <table id=t style='display:inline-table'><tr><td id=a>AA</td></tr></table> after</div>",
        RESET,
        800.0,
    );
    close(page.rect("t").width, 16.0);
    assert!(page.rect("t").x >= 48.0 - 0.1);
}

#[test]
fn nested_tables_lay_out_independently() {
    let page = table_page(
        "<table id=outer><tr><td id=oc><table id=inner><tr><td id=ic>IIII</td></tr></table></td></tr></table>",
        "",
    );
    close(page.rect("inner").width, 32.0);
    close(page.rect("outer").width, 32.0);
    close(page.rect("ic").x, page.rect("oc").x);
}

#[test]
fn absolutely_positioned_child_of_table_does_not_take_a_row() {
    let page = table_page(
        "<table id=t style='position: relative'><tr><td id=a>A</td></tr>\
         <div id=abs style='position:absolute; left: 3px; top: 4px; width: 5px; height: 5px'></div></table>",
        "",
    );
    assert!(page.has_box("abs"));
    close(page.rect("t").height, LINE);
}

#[test]
fn table_width_percentage_resolves_against_the_container() {
    let page = Page::new(
        "<div style='width: 400px'><table id=t style='width: 50%'><tr><td id=a>A</td></tr></table></div>",
        RESET,
        800.0,
    );
    close(page.rect("t").width, 200.0);
    close(page.rect("a").width, 200.0);
}

#[test]
fn table_margins_and_auto_centering() {
    let page = Page::new(
        "<table id=t style='width: 200px; margin: 0 auto'><tr><td>A</td></tr></table>",
        RESET,
        800.0,
    );
    close(page.rect("t").x, 300.0);
    let aligned = Page::new(
        "<table id=t align=right width=200><tr><td>A</td></tr></table>",
        RESET,
        800.0,
    );
    close(aligned.rect("t").x, 600.0);
}

// ---- BlockAlign (-webkit-left/center/right) ---------------------------

#[test]
fn webkit_text_align_values_place_fixed_width_blocks() {
    let page = Page::new(
        "<div style='text-align:-webkit-left'><div id=l style='width:100px'>x</div></div>\
         <div style='text-align:-webkit-center'><div id=c style='width:100px'>x</div></div>\
         <div style='text-align:-webkit-right'><div id=r style='width:100px'>x</div></div>\
         <div style='text-align:center'><div id=plain style='width:100px'>x</div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("l").x, 0.0);
    close(page.rect("c").x, 350.0);
    close(page.rect("r").x, 700.0);
    // Plain `text-align: center` does not move blocks.
    close(page.rect("plain").x, 0.0);
}

#[test]
fn moz_aliases_align_blocks_too() {
    let page = Page::new(
        "<div style='text-align:-moz-center'><div id=c style='width:100px'>x</div></div>\
         <div style='text-align:-moz-right'><div id=r style='width:100px'>x</div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("c").x, 350.0);
    close(page.rect("r").x, 700.0);
}

#[test]
fn block_alignment_inherits_and_auto_margins_win() {
    let page = Page::new(
        "<div style='text-align:-webkit-center'><div><div id=deep style='width:100px'>x</div></div></div>\
         <div style='text-align:-webkit-center'>\
         <div id=left style='width:100px; margin-left:auto; margin-right:0'>x</div>\
         <div id=both style='width:100px; margin-left:auto; margin-right:auto'>x</div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("deep").x, 350.0);
    close(page.rect("left").x, 700.0);
    close(page.rect("both").x, 350.0);
}

#[test]
fn block_alignment_respects_fixed_margins_and_overflow() {
    let page = Page::new(
        "<div style='text-align:-webkit-right'>\
         <div id=m style='width:100px; margin-left: 10px; margin-right: 20px'>x</div>\
         <div id=wide style='width:900px'>x</div></div>",
        "body { margin: 0 }",
        800.0,
    );
    // Free space is 800 - 100 - 30 = 670, all given to the left.
    close(page.rect("m").x, 10.0 + 670.0);
    // An over-wide box is not shifted.
    close(page.rect("wide").x, 0.0);
}

#[test]
fn auto_width_blocks_are_unaffected_by_block_alignment() {
    let page = Page::new(
        "<div style='text-align:-webkit-center'><div id=fill>x</div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("fill").x, 0.0);
    close(page.rect("fill").width, 800.0);
}

#[test]
fn max_width_clamped_block_is_aligned_after_clamping() {
    let page = Page::new(
        "<div style='text-align:-webkit-center'><div id=a style='width:500px; max-width:200px'>x</div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("a").width, 200.0);
    close(page.rect("a").x, 300.0);
    let page = Page::new(
        "<div style='text-align:-webkit-right'><div id=a style='width:50px; min-width:200px'>x</div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("a").x, 600.0);
}

#[test]
fn center_element_and_align_attribute_on_div_and_table_parts() {
    let page = Page::new(
        "<center><div id=c style='width:100px'>x</div></center>\
         <div align=right><div id=r style='width:100px'>x</div></div>\
         <table width=100%><tr><td align=center><div id=cell style='width:100px'>x</div></td></tr></table>",
        "body { margin: 0 } td { padding: 0 } table { border-spacing: 0 }",
        800.0,
    );
    close(page.rect("c").x, 350.0);
    close(page.rect("r").x, 700.0);
    close(page.rect("cell").x, 350.0);
}

// ---- flex -------------------------------------------------------------

#[test]
fn flex_items_are_blockified() {
    let page = Page::new(
        "<div style='display:flex'><span id=a style='display:inline-block;width:10px'>A</span>\
         <span id=b style='display:inline;width:10px'>B</span></div>",
        "body { margin: 0 }",
        800.0,
    );
    // Both are flex items laid out side by side with their widths.
    close(page.rect("a").width, 10.0);
    close(page.rect("b").width, 10.0);
    close(page.rect("b").x, 10.0);
}

#[test]
fn flex_item_max_width_clamps_growth_and_basis() {
    let page = Page::new(
        "<div style='display:flex'><div id=a style='flex:1 1 0; max-width:100px'>A</div>\
         <div id=b style='flex:1 1 0'>B</div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("a").width, 100.0);
    let page = Page::new(
        "<div style='display:flex'><div id=a style='width:500px; max-width:100px'>A</div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("a").width, 100.0);
}

#[test]
fn flex_item_margins_reduce_free_space() {
    let page = Page::new(
        "<div style='display:flex'><div id=a style='flex:1; margin: 0 10px'>A</div>\
         <div id=b style='width: 100px; margin-left: 20px'>B</div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("a").x, 10.0);
    close(page.rect("a").width, 800.0 - 20.0 - 100.0 - 20.0);
    close(page.rect("b").x, 800.0 - 100.0);
}

#[test]
fn auto_margins_on_both_main_axis_sides_split_free_space() {
    let page = Page::new(
        "<div style='display:flex'><div id=a style='width:100px; margin: 0 auto'>A</div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("a").x, 350.0);
}

#[test]
fn auto_margin_start_pushes_item_to_the_end_and_beats_justify_content() {
    let page = Page::new(
        "<div style='display:flex; justify-content:center'><div id=a style='width:100px; margin-left:auto'>A</div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("a").x, 700.0);
}

#[test]
fn justify_content_variants() {
    let css = |value: &str| {
        format!(
            "<div style='display:flex; justify-content:{value}'>\
             <div id=a style='width:100px'>A</div><div id=b style='width:100px'>B</div></div>"
        )
    };
    let get = |value: &str| {
        let page = Page::new(&css(value), "body { margin: 0 }", 800.0);
        (page.rect("a").x, page.rect("b").x)
    };
    let (a, b) = get("flex-start");
    close(a, 0.0);
    close(b, 100.0);
    let (a, b) = get("flex-end");
    close(a, 600.0);
    close(b, 700.0);
    let (a, b) = get("center");
    close(a, 300.0);
    close(b, 400.0);
    let (a, b) = get("space-between");
    close(a, 0.0);
    close(b, 700.0);
    let (a, b) = get("space-around");
    close(a, 150.0);
    close(b, 550.0);
    let (a, b) = get("space-evenly");
    close(a, 200.0);
    close(b, 500.0);
}

#[test]
fn overflowing_flex_items_center_both_ways_but_space_between_starts() {
    let page = Page::new(
        "<div style='display:flex; justify-content:center'>\
         <div id=a style='width:600px; flex-shrink:0'>A</div><div id=b style='width:600px; flex-shrink:0'>B</div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("a").x, -200.0);
    let page = Page::new(
        "<div style='display:flex; justify-content:space-between'>\
         <div id=a style='width:600px; flex-shrink:0'>A</div><div id=b style='width:600px; flex-shrink:0'>B</div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("a").x, 0.0);
    close(page.rect("b").x, 600.0);
}

#[test]
fn align_self_overrides_align_items_in_a_row() {
    let page = Page::new(
        "<div style='display:flex; align-items:flex-start; height:100px'>\
         <div id=auto style='width:10px; height:20px'></div>\
         <div id=c style='width:10px; height:20px; align-self:center'></div>\
         <div id=e style='width:10px; height:20px; align-self:flex-end'></div>\
         <div id=s style='width:10px; align-self:stretch'></div>\
         <div id=end2 style='width:10px; height:20px; align-self:end'></div>\
         <div id=ss style='width:10px; height:20px; align-self:self-start'></div>\
         <div id=se style='width:10px; height:20px; align-self:self-end'></div>\
         <div id=bl style='width:10px; height:20px; align-self:baseline'></div>\
         <div id=bogus style='width:10px; height:20px; align-self:wobble'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("auto").y, 0.0);
    close(page.rect("c").y, 40.0);
    close(page.rect("e").y, 80.0);
    close(page.rect("s").height, 100.0);
    close(page.rect("end2").y, 80.0);
    close(page.rect("ss").y, 0.0);
    close(page.rect("se").y, 80.0);
    close(page.rect("bl").y, 0.0);
    close(page.rect("bogus").y, 0.0);
}

#[test]
fn align_items_values_in_a_row() {
    for (value, expected_y) in [
        ("flex-start", 0.0),
        ("start", 0.0),
        ("self-start", 0.0),
        ("center", 40.0),
        ("flex-end", 80.0),
        ("end", 80.0),
        ("self-end", 80.0),
        ("baseline", 0.0),
    ] {
        let page = Page::new(
            &format!(
                "<div style='display:flex; align-items:{value}; height:100px'>\
                 <div id=a style='width:10px; height:20px'></div></div>"
            ),
            "body { margin: 0 }",
            800.0,
        );
        close(page.rect("a").y, expected_y);
    }
    for value in ["normal", "stretch", "bogus"] {
        let page = Page::new(
            &format!(
                "<div style='display:flex; align-items:{value}; height:100px'>\
                 <div id=a style='width:10px'></div></div>"
            ),
            "body { margin: 0 }",
            800.0,
        );
        close(page.rect("a").height, 100.0);
    }
}

#[test]
fn baseline_aligns_flex_items_using_their_first_line_baseline() {
    let page = Page::new(
        "<div style='display:flex; align-items:baseline; height:100px'>\
         <div id=small style='font-size:10px'>small</div>\
         <div id=large style='font-size:30px'>large</div></div>",
        "body { margin: 0 }",
        800.0,
    );
    // The larger text starts at the container's cross-start edge. The small
    // item is lowered so both first line baselines coincide.
    close(page.rect("large").y, 0.0);
    close(page.rect("small").y, 18.0);
}

#[test]
fn first_and_last_baseline_values_are_applied() {
    for value in ["first baseline", "last baseline"] {
        let page = Page::new(
            &format!(
                "<div style='display:flex; align-items:{value}; height:100px'>\
                 <div id=small style='font-size:10px'>small<br>line</div>\
                 <div id=large style='font-size:30px'>large<br>line</div></div>"
            ),
            "body { margin: 0 }",
            800.0,
        );
        assert!(
            page.rect("small").y > 0.0,
            "{value} should offset the small item"
        );
    }
}

#[test]
fn safe_cross_axis_alignment_falls_back_to_start_on_overflow() {
    let safe = Page::new(
        "<div style='display:flex; align-items:safe center; height:100px'>\
         <div id=item style='height:200px; width:10px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    let unsafe_page = Page::new(
        "<div style='display:flex; align-items:unsafe center; height:100px'>\
         <div id=item style='height:200px; width:10px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(safe.rect("item").y, 0.0);
    close(unsafe_page.rect("item").y, -50.0);
}

#[test]
fn stretch_fills_the_cross_axis_in_a_column_flex_container() {
    let page = Page::new(
        "<div style='display:flex; flex-direction:column; align-items:stretch;\
         width:200px; height:100px'><div id=item>content</div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("item").width, 200.0);
}

#[test]
fn stretch_respects_cross_axis_min_and_max_constraints() {
    let page = Page::new(
        "<div style='display:flex; align-items:stretch; height:100px'>\
         <div id=min style='width:10px; min-height:120px'></div>\
         <div id=max style='width:10px; max-height:30px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("min").height, 120.0);
    close(page.rect("max").height, 30.0);

    let page = Page::new(
        "<div style='display:flex; flex-direction:column; align-items:stretch; width:100px'>\
         <div id=min style='height:10px; min-width:120px'></div>\
         <div id=max style='height:10px; max-width:30px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("min").width, 120.0);
    close(page.rect("max").width, 30.0);
}

#[test]
fn align_items_centers_items_inside_each_wrapped_line() {
    let page = Page::new(
        "<div style='display:flex; flex-wrap:wrap; align-items:center;\
         align-content:stretch; width:100px; height:200px'>\
         <div id=first style='width:100px; height:20px'></div>\
         <div id=second style='width:100px; height:20px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("first").y, 40.0);
    close(page.rect("second").y, 140.0);
}

#[test]
fn wrap_reverse_places_lines_from_the_cross_end_before_aligning_items() {
    let page = Page::new(
        "<div style='display:flex; flex-wrap:wrap-reverse; align-items:flex-start;\
         align-content:flex-start; width:100px; height:200px'>\
         <div id=first style='width:100px; height:20px'></div>\
         <div id=second style='width:100px; height:20px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("first").y, 180.0);
    close(page.rect("second").y, 160.0);
}

#[test]
fn direct_text_in_a_flex_container_becomes_an_anonymous_flex_item() {
    let page = Page::new(
        "<div id=container style='display:flex; align-items:center; height:100px'>\
         direct text <span id=span>inline child</span></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("span").y, 40.4);
}

#[test]
fn direct_text_in_a_grid_container_becomes_an_anonymous_grid_item() {
    let page = Page::new(
        "<div id=container style='display:grid; align-items:center; height:100px'>\
         direct text <span id=span>inline child</span></div>",
        "body { margin: 0 }",
        800.0,
    );
    // The anonymous text item and the inline child auto-place into separate
    // implicit rows in the full Grid engine. The child therefore starts in
    // the second row rather than sharing the flex-style inline position.
    close(page.rect("span").y, 65.4);
}

#[test]
fn baseline_sharing_reserves_the_largest_ascent_and_descent() {
    let page = Page::new(
        "<div id=container style='display:flex; align-items:baseline'>\
         <div style='font-size:40px; line-height:100px'>large</div>\
         <div style='font-size:10px; line-height:100px'>small</div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("container").height, 109.0);
}

#[test]
fn webkit_box_align_baseline_reaches_baseline_flex_alignment() {
    let page = Page::new(
        "<div id=container style='display:-webkit-box; -webkit-box-align:baseline'>\
         <div style='font-size:40px; line-height:100px'>large</div>\
         <div style='font-size:10px; line-height:100px'>small</div></div>",
        "body { margin: 0 }",
        800.0,
    );
    // The shared baseline line has the same ascent/descent as the standard
    // `align-items: baseline` path, including the larger descent reserve.
    close(page.rect("container").height, 109.0);
}

#[test]
fn align_items_affects_a_single_implicit_grid_cell() {
    let page = Page::new(
        "<div id=center style='display:grid; align-items:center; width:100px; height:100px'>\
         <div id=center-item style='width:20px; height:10px'></div></div>\
         <div id=stretch style='display:grid; align-items:stretch; width:100px; height:100px'>\
         <div id=stretch-item style='width:20px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("center-item").y, 45.0);
    close(page.rect("stretch-item").height, 100.0);
}

#[test]
fn grid_item_align_self_overrides_align_items_in_a_single_cell() {
    let page = Page::new(
        "<div style='display:grid; align-items:start; width:100px; height:100px'>\
         <div id=item style='width:20px; height:10px; align-self:center'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("item").y, 45.0);
}

#[test]
fn grid_align_content_positions_a_short_implicit_row() {
    let page = Page::new(
        "<div style='display:grid; align-items:start; align-content:center;\
         width:100px; height:100px'><div id=item style='width:20px; height:10px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("item").y, 45.0);
}

#[test]
fn inline_grid_preserves_its_inline_outer_display_and_aligns_items() {
    let page = Page::new(
        "<div><span id=container style='display:inline-grid; align-items:center;\
         width:100px; height:100px'><span id=item style='width:20px; height:10px'></span></span></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("container").width, 100.0);
    close(page.rect("item").y - page.rect("container").y, 45.0);
}

#[test]
fn webkit_align_items_works_in_inline_grid() {
    let page = Page::new(
        "<div><span id=container style='display:inline-grid; -webkit-align-items:end;\
         width:100px; height:100px'><span id=item style='width:20px; height:10px'></span></span></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("item").y - page.rect("container").y, 90.0);
}

#[test]
fn webkit_box_align_works_in_inline_box() {
    let page = Page::new(
        "<div><span id=container style='display:-webkit-inline-box; -webkit-box-align:end;\
         width:100px; height:100px'><span id=item style='width:20px; height:10px'></span></span></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("item").y - page.rect("container").y, 90.0);
}

#[test]
fn column_flex_start_and_end_follow_rtl_direction() {
    let page = Page::new(
        "<div style='display:flex; flex-direction:column; direction:rtl;\
         align-items:flex-start; width:100px; height:100px'><div id=start style='width:20px; height:10px'></div></div>\
         <div style='display:flex; flex-direction:column; direction:rtl;\
         align-items:flex-end; width:100px; height:100px'><div id=end style='width:20px; height:10px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("start").x, 80.0);
    close(page.rect("end").x, 0.0);
}

#[test]
fn wrapped_rtl_columns_stack_from_the_cross_end() {
    let page = Page::new(
        "<div style='display:flex; flex-direction:column; flex-wrap:wrap;\
         direction:rtl; align-items:flex-start; align-content:flex-start;\
         width:200px; height:50px'>\
         <div id=first style='width:20px; height:50px'></div>\
         <div id=second style='width:20px; height:50px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("first").x, 180.0);
    close(page.rect("second").x, 160.0);
}

#[test]
fn reverse_flex_directions_reverse_the_main_axis() {
    let page = Page::new(
        "<div style='display:flex; flex-direction:row-reverse; width:100px; height:20px'>\
         <div id=row style='width:20px; height:10px'></div></div>\
         <div style='display:flex; flex-direction:column-reverse; width:20px; height:100px'>\
         <div id=column style='width:10px; height:20px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("row").x, 80.0);
    close(page.rect("column").y, 100.0);
}

#[test]
fn physical_left_and_right_align_column_items_in_ltr_and_rtl() {
    let page = Page::new(
        "<div style='display:flex; flex-direction:column; align-items:left; width:100px; height:20px'>\
         <div id=ltr-left style='width:20px; height:10px'></div></div>\
         <div style='display:flex; flex-direction:column; align-items:right; direction:rtl; width:100px; height:20px'>\
         <div id=rtl-right style='width:20px; height:10px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("ltr-left").x, 0.0);
    close(page.rect("rtl-right").x, 80.0);
}

#[test]
fn last_baseline_reserves_the_item_descent() {
    let page = Page::new(
        "<div id=container style='display:flex; align-items:last baseline'>\
         <div style='font-size:40px; line-height:100px'>large<br>line</div>\
         <div style='font-size:10px; line-height:120px'>small<br>line</div></div>",
        "body { margin: 0 }",
        800.0,
    );
    assert!(page.rect("container").height >= 120.0);
}

#[test]
fn baseline_alignment_synthesizes_a_baseline_for_empty_items() {
    let page = Page::new(
        "<div style='display:flex; align-items:baseline; height:100px'>\
         <div id=text>text</div><div id=empty style='height:20px; width:10px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    // The empty item contributes its bottom edge as a baseline, lowering the
    // text item so the two synthesized/alphabetic baselines coincide.
    assert!(page.rect("text").y > 0.0);
}

#[test]
fn safe_and_unsafe_logical_start_values_are_accepted() {
    for value in [
        "safe start",
        "unsafe start",
        "safe self-start",
        "unsafe self-start",
    ] {
        let page = Page::new(
            &format!(
                "<div style='display:flex; flex-direction:column; align-items:{value}; width:100px; height:20px'>\
                 <div id=item style='width:20px; height:10px'></div></div>"
            ),
            "body { margin: 0 }",
            800.0,
        );
        close(page.rect("item").x, 0.0);
    }
}

#[test]
fn baseline_alignment_in_a_column_falls_back_to_cross_start() {
    let page = Page::new(
        "<div style='display:flex; flex-direction:column; align-items:baseline; width:100px'>\
         <div id=first style='width:20px; font-size:40px'>first</div>\
         <div id=second style='width:20px; font-size:10px'>second</div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("first").x, 0.0);
    close(page.rect("second").x, 0.0);
}

#[test]
fn rtl_cross_axis_auto_margins_use_logical_start_and_end() {
    let page = Page::new(
        "<div style='display:flex; flex-direction:column; direction:rtl;\
         align-items:flex-start; width:100px; height:20px'>\
         <div id=item style='width:20px; height:10px; margin-left:auto'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("item").x, 80.0);
}

#[test]
fn vertical_writing_mode_rows_use_the_vertical_main_axis() {
    let page = Page::new(
        "<div style='display:flex; flex-direction:row; writing-mode:vertical-rl;\
         align-items:flex-start; width:100px; height:200px'>\
         <div id=rl style='width:20px; height:30px'></div></div>\
         <div style='display:flex; flex-direction:row; writing-mode:vertical-lr;\
         align-items:flex-start; width:100px; height:200px'>\
         <div id=lr style='width:20px; height:30px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("rl").x, 80.0);
    close(page.rect("rl").y, 0.0);
    close(page.rect("lr").x, 0.0);
    close(page.rect("lr").y, 200.0);
}

#[test]
fn vertical_writing_mode_columns_use_the_horizontal_main_axis() {
    let page = Page::new(
        "<div style='display:flex; flex-direction:column; writing-mode:vertical-rl;\
         align-items:flex-end; width:200px; height:100px'>\
         <div id=rl style='width:20px; height:20px'></div></div>\
         <div style='display:flex; flex-direction:column; writing-mode:vertical-lr;\
         align-items:flex-end; width:200px; height:100px'>\
         <div id=lr style='width:20px; height:20px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("rl").x, 180.0);
    close(page.rect("rl").y, 80.0);
    close(page.rect("lr").x, 0.0);
    close(page.rect("lr").y, 180.0);
}

#[test]
fn rtl_reverses_the_inline_main_axis_in_vertical_rows() {
    let page = Page::new(
        "<div style='display:flex; flex-direction:row; writing-mode:vertical-rl;\
         direction:rtl; align-items:flex-start; width:100px; height:200px'>\
         <div id=item style='width:20px; height:30px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("item").y, 170.0);
}

#[test]
fn vertical_writing_mode_rows_wrap_across_the_cross_axis() {
    let page = Page::new(
        "<div style='display:flex; flex-direction:row; writing-mode:vertical-rl;\
         flex-wrap:wrap; align-items:flex-start; align-content:flex-start;\
         width:200px; height:50px'>\
         <div id=first style='width:20px; height:50px'></div>\
         <div id=second style='width:20px; height:50px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("first").x, 180.0);
    close(page.rect("second").x, 160.0);
}

#[test]
fn vertical_writing_mode_wrap_reverse_uses_the_cross_end() {
    let page = Page::new(
        "<div style='display:flex; flex-direction:row; writing-mode:vertical-rl;\
         flex-wrap:wrap-reverse; align-items:flex-start; align-content:flex-start;\
         width:200px; height:50px'>\
         <div id=first style='width:20px; height:50px'></div>\
         <div id=second style='width:20px; height:50px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("first").x, 0.0);
    close(page.rect("second").x, 20.0);
}

#[test]
fn vertical_writing_mode_columns_wrap_along_the_inline_cross_axis() {
    let page = Page::new(
        "<div style='display:flex; flex-direction:column; writing-mode:vertical-rl;\
         flex-wrap:wrap; align-items:center; align-content:flex-start;\
         width:100px; height:100px'>\
         <div id=first style='width:60px; height:20px'></div>\
         <div id=second style='width:60px; height:20px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("first").x, 40.0);
    close(page.rect("first").y, 0.0);
    close(page.rect("second").x, 40.0);
    close(page.rect("second").y, 20.0);
}

#[test]
fn rtl_reverses_the_inline_cross_axis_in_vertical_columns() {
    let page = Page::new(
        "<div style='display:flex; flex-direction:column; writing-mode:vertical-rl;\
         direction:rtl; align-items:flex-start; width:20px; height:100px'>\
         <div id=start style='width:10px; height:20px'></div></div>\
         <div style='display:flex; flex-direction:column; writing-mode:vertical-rl;\
         direction:rtl; align-items:flex-end; width:20px; height:100px'>\
         <div id=end style='width:10px; height:20px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("start").y, 80.0);
    close(page.rect("end").y, 100.0);
}

#[test]
fn vertical_writing_mode_column_wrap_reverse_uses_the_cross_end() {
    let page = Page::new(
        "<div style='display:flex; flex-direction:column; writing-mode:vertical-rl;\
         flex-wrap:wrap-reverse; align-items:flex-start; align-content:flex-start;\
         width:100px; height:100px'>\
         <div id=first style='width:60px; height:20px'></div>\
         <div id=second style='width:60px; height:20px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("first").y, 80.0);
    close(page.rect("second").y, 60.0);
}

#[test]
fn sideways_writing_modes_use_the_vertical_flex_axes() {
    let page = Page::new(
        "<div style='display:flex; flex-direction:row; writing-mode:sideways-rl;\
         align-items:flex-start; width:100px; height:200px'>\
         <div id=rl style='width:20px; height:30px'></div></div>\
         <div style='display:flex; flex-direction:row; writing-mode:sideways-lr;\
         align-items:flex-start; width:100px; height:200px'>\
         <div id=lr style='width:20px; height:30px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("rl").x, 80.0);
    close(page.rect("rl").y, 0.0);
    close(page.rect("lr").x, 0.0);
    close(page.rect("lr").y, 200.0);
}

#[test]
fn vertical_flex_axes_resolve_logical_inline_and_block_sizes() {
    let page = Page::new(
        "<div style='display:flex; flex-direction:row; writing-mode:vertical-rl;\
         align-items:flex-start; inline-size:200px; block-size:100px'>\
         <div id=item style='inline-size:30px; block-size:20px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("item").x, 80.0);
    close(page.rect("item").y, 0.0);
    close(page.rect("item").width, 20.0);
    close(page.rect("item").height, 30.0);
}

#[test]
fn vertical_flex_axes_resolve_logical_min_max_sizes() {
    let page = Page::new(
        "<div style='display:flex; flex-direction:row; writing-mode:vertical-rl;\
         align-items:stretch; inline-size:100px; block-size:100px'>\
         <div id=item style='min-inline-size:120px; max-block-size:30px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("item").height, 120.0);
    close(page.rect("item").width, 30.0);
}

#[test]
fn physical_left_and_right_follow_vertical_writing_cross_direction() {
    let page = Page::new(
        "<div style='display:flex; flex-direction:row; writing-mode:vertical-rl;\
         align-items:left; width:100px; height:100px'>\
         <div id=left style='width:20px; height:20px'></div></div>\
         <div style='display:flex; flex-direction:row; writing-mode:vertical-rl;\
         align-items:right; width:100px; height:100px'>\
         <div id=right style='width:20px; height:20px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("left").x, 0.0);
    close(page.rect("right").x, 80.0);
}

#[test]
fn vertical_row_inline_flex_uses_column_intrinsic_width() {
    let page = Page::new(
        "<div><span id=container style='display:inline-flex; flex-direction:row;\
         writing-mode:vertical-rl; height:100px'>\
         <span style='display:block; width:20px; height:20px'>A</span>\
         <span style='display:block; width:40px; height:20px'>B</span></span></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("container").width, 40.0);
}

#[test]
fn vertical_row_flex_uses_column_gap_on_the_main_axis() {
    let page = Page::new(
        "<div style='display:flex; flex-direction:row; writing-mode:vertical-rl;\
         column-gap:11px; row-gap:7px; width:100px; height:100px'>\
         <div id=first style='width:20px; height:20px'></div>\
         <div id=second style='width:20px; height:20px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("first").y, 0.0);
    close(page.rect("second").y, 31.0);
}

#[test]
fn vertical_flex_item_edge_percentages_use_the_inline_size() {
    let page = Page::new(
        "<div style='display:flex; flex-direction:row; writing-mode:vertical-rl;\
         align-items:flex-start; width:100px; height:200px'>\
         <div id=item style='width:20px; height:20px; margin-top:10%; padding-bottom:10px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    // In vertical writing the inline size is the 200px height, so 10% is
    // 20px. The physical bottom padding remains part of the item height.
    close(page.rect("item").y, 20.0);
    close(page.rect("item").height, 30.0);
}

#[test]
fn align_self_overrides_align_items_in_vertical_writing() {
    let page = Page::new(
        "<div style='display:flex; flex-direction:row; writing-mode:vertical-rl;\
         align-items:flex-start; width:100px; height:100px'>\
         <div id=item style='width:20px; height:20px; align-self:flex-end'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("item").x, 0.0);
}

#[test]
fn stretch_is_blocked_by_a_definite_height_and_auto_cross_margins() {
    let page = Page::new(
        "<div style='display:flex; height:100px'>\
         <div id=fixed style='width:10px; height:30px'></div>\
         <div id=margin style='width:10px; margin-top:auto'>x</div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("fixed").height, 30.0);
    // An `auto` cross margin disables stretch and pushes the item down.
    close(page.rect("margin").height, LINE);
    close(page.rect("margin").y, 100.0 - LINE);
}

#[test]
fn auto_cross_margins_center_in_both_axes() {
    let page = Page::new(
        "<div style='display:flex; height:100px'>\
         <div id=a style='width:10px; height:20px; margin: auto'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("a").y, 40.0);
    close(page.rect("a").x, 395.0);
}

#[test]
fn column_flex_auto_margins_and_alignment() {
    let page = Page::new(
        "<div style='display:flex; flex-direction:column; height:200px; width:400px'>\
         <div id=a style='height:20px; margin-top:auto'></div>\
         <div id=b style='height:20px; margin: 0 auto; width:100px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("a").y, 200.0 - 40.0 - 0.0);
    close(page.rect("a").width, 400.0);
    close(page.rect("b").x, 150.0);
}

#[test]
fn column_flex_items_shrink_to_fit_when_not_stretched() {
    let page = Page::new(
        "<div style='display:flex; flex-direction:column; width:400px; align-items:flex-start'>\
         <div id=a>AAAA</div><div id=b style='align-self:flex-end'>BB</div>\
         <div id=c style='align-self:center'>CCCCCC</div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("a").width, 32.0);
    close(page.rect("a").x, 0.0);
    close(page.rect("b").width, 16.0);
    close(page.rect("b").x, 384.0);
    close(page.rect("c").x, (400.0 - 48.0) / 2.0);
}

#[test]
fn column_flex_item_wider_than_container_is_capped() {
    let page = Page::new(
        "<div style='display:flex; flex-direction:column; width:50px; align-items:center'>\
         <div id=a>AAA AAA AAA AAA AAA</div></div>",
        "body { margin: 0 }",
        800.0,
    );
    assert!(page.rect("a").width <= 50.0 + 0.01);
    // An unbreakable word keeps its min-content width instead.
    let page = Page::new(
        "<div style='display:flex; flex-direction:column; width:50px; align-items:center'>\
         <div id=a>AAAAAAAAAAAA</div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("a").width, 96.0);
}

#[test]
fn flex_container_height_is_largest_item_with_margins() {
    let page = Page::new(
        "<div id=c style='display:flex'><div style='height:30px; margin: 5px 0; width: 10px'></div>\
         <div style='height:10px; width: 10px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("c").height, 40.0);
}

#[test]
fn definite_container_height_wins_over_smaller_items() {
    let page = Page::new(
        "<div id=c style='display:flex; height:100px'><div style='height:10px; width: 10px'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("c").height, 100.0);
}

#[test]
fn flex_shrink_with_margins_and_gap() {
    let page = Page::new(
        "<div style='display:flex; gap: 10px'><div id=a style='width:500px; margin-right: 10px'>A</div>\
         <div id=b style='width:500px'>B</div></div>",
        "body { margin: 0 }",
        800.0,
    );
    // 1000 + 10 + 10 = 1020; overflow 220 shrunk equally.
    close(page.rect("a").width, 390.0);
    close(page.rect("b").width, 390.0);
}

#[test]
fn flex_grow_ratio_and_min_width_floor() {
    let page = Page::new(
        "<div style='display:flex'><div id=a style='flex:1 1 0; min-width: 500px'>A</div>\
         <div id=b style='flex:3 1 0'>B</div></div>",
        "body { margin: 0 }",
        800.0,
    );
    assert!(page.rect("a").width >= 500.0 - 0.01);
}

#[test]
fn row_flex_container_intrinsic_width_sums_items() {
    let page = Page::new(
        "<div style='width: 0'>\
         <div id=f style='display:flex; width: max-content; gap: 5px'>\
         <div style='width: 30px'>A</div><div>BBBB</div></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("f").width, 30.0 + 5.0 + 32.0);
    let page = Page::new(
        "<div id=f style='display:flex; width: min-content; gap: 5px'><div>AA</div><div>CC</div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("f").width, 16.0 + 5.0 + 16.0);
}

#[test]
fn inline_flex_shrinks_to_the_sum_of_its_items() {
    let page = Page::new(
        "<div><span id=f style='display:inline-flex'><span style='width:30px; display:block'>A</span><span style='width:20px; display:block'>B</span></span></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("f").width, 50.0);
}

#[test]
fn intrinsic_outer_sizes_clamp_by_min_and_max_width() {
    let page = Page::new(
        "<div style='display:flex; width: max-content'>\
         <div id=a style='width: 100px; max-width: 40px'>A</div>\
         <div id=b style='min-width: 70px'>B</div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("a").width, 40.0);
    assert!(page.rect("b").width >= 70.0 - 0.01);
}

// ---- Dimension::Calc --------------------------------------------------

#[test]
fn calc_width_and_height_resolve_against_the_container() {
    let page = Page::new(
        "<div style='width: 400px; height: 300px'>\
         <div id=a style='width: calc(100% - 50px); height: calc(50% + 10px)'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("a").width, 350.0);
    close(page.rect("a").height, 160.0);
}

#[test]
fn calc_with_only_lengths_is_a_plain_length() {
    let page = Page::new(
        "<div id=a style='width: calc(10px + 2em); height: calc(2 * 7px)'></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("a").width, 42.0);
    close(page.rect("a").height, 14.0);
}

#[test]
fn calc_in_margins_padding_and_min_max() {
    let page = Page::new(
        "<div style='width: 400px'>\
         <div id=a style='margin-left: calc(25% + 10px); width: 50px'></div>\
         <div id=b style='width: 10px; min-width: calc(50% - 20px)'></div>\
         <div id=c style='width: 300px; max-width: calc(50% + 5px)'></div>\
         <div id=d style='padding-left: calc(10% + 4px)'></div></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("a").x, 110.0);
    close(page.rect("b").width, 180.0);
    close(page.rect("c").width, 205.0);
    close(page.layout_box("d").padding.left, 44.0);
}

#[test]
fn invalid_calc_is_ignored() {
    let page = Page::new(
        "<div id=a style='width: calc(2px * 3px); height: 20px'></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("a").width, 800.0);
}

#[test]
fn negative_pure_length_calc_width_is_rejected_but_negative_margin_is_allowed() {
    let page = Page::new(
        "<div id=a style='width: calc(-10px); margin-left: calc(-10px)'></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("a").x, -10.0);
    close(page.rect("a").width, 810.0);
}

// ---- atomic inline vertical-align -------------------------------------

fn atomic_y(css_value: &str) -> (f32, f32) {
    let page = Page::new(
        &format!(
            "<div id=line style='font-size:16px'>text<span id=a style='display:inline-block; width:10px; height:40px; vertical-align:{css_value}'></span></div>"
        ),
        "body { margin: 0 }",
        800.0,
    );
    (page.rect("a").y, page.rect("line").height)
}

#[test]
fn baseline_atomic_sits_on_the_baseline() {
    let (y, height) = atomic_y("baseline");
    close(y, 0.0);
    assert!(height >= 40.0);
}

#[test]
fn top_and_bottom_atomics_align_with_the_line_box() {
    let (top, height) = atomic_y("top");
    close(top, 0.0);
    let (bottom, bottom_height) = atomic_y("bottom");
    close(bottom, bottom_height - 40.0);
    assert!(height >= 40.0 - 0.01);
}

#[test]
fn top_atomic_taller_than_the_text_grows_the_line() {
    let page = Page::new(
        "<div id=line>x<span id=a style='display:inline-block; width:10px; height:50px; vertical-align:top'></span></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("line").height, 50.0);
    let page = Page::new(
        "<div id=line>x<span id=a style='display:inline-block; width:10px; height:50px; vertical-align:bottom'></span></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("line").height, 50.0);
    close(page.rect("a").y, 0.0);
}

#[test]
fn middle_aligned_small_atomic_is_centered_on_x_height() {
    let page = Page::new(
        "<div id=line>x<span id=a style='display:inline-block; width:10px; height:8px; vertical-align:middle'></span></div>",
        "body { margin: 0 }",
        800.0,
    );
    // Baseline is 14.4 below the top; the box centers on baseline - 0.25em.
    close(page.rect("a").y, 14.4 - 4.0 - 4.0);
}

#[test]
fn text_top_atomic_aligns_with_the_top_of_the_content_area() {
    let page = Page::new(
        "<div id=line>x<span id=a style='display:inline-block; width:10px; height:8px; vertical-align:text-top'></span></div>",
        "body { margin: 0 }",
        800.0,
    );
    // Ascent is 12.8; the line-gap half-leading is 1.6.
    close(page.rect("a").y, 1.6);
}

#[test]
fn text_bottom_atomic_aligns_with_the_bottom_of_the_content_area() {
    let page = Page::new(
        "<div id=line>x<span id=a style='display:inline-block; width:10px; height:8px; vertical-align:text-bottom'></span></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("a").y, 1.6 + 12.8 + 3.2 - 8.0);
}

#[test]
fn sub_and_super_move_atomics_below_and_above_the_baseline() {
    let page = Page::new(
        "<div id=line>x<span id=a style='display:inline-block; width:10px; height:8px; vertical-align:super'></span>\
         <span id=b style='display:inline-block; width:10px; height:8px; vertical-align:baseline'></span>\
         <span id=c style='display:inline-block; width:10px; height:8px; vertical-align:sub'></span></div>",
        "body { margin: 0 }",
        800.0,
    );
    assert!(page.rect("a").y < page.rect("b").y - 1.0);
    assert!(page.rect("c").y > page.rect("b").y + 1.0);
}

#[test]
fn baseline_shift_lengths_raise_atomics() {
    let page = Page::new(
        "<div id=line>x<span id=a style='display:inline-block; width:10px; height:8px; vertical-align:5px'></span>\
         <span id=b style='display:inline-block; width:10px; height:8px; vertical-align:-5px'></span></div>",
        "body { margin: 0 }",
        800.0,
    );
    assert!(page.rect("a").y < page.rect("b").y - 9.9);
}

#[test]
fn replaced_like_atomic_with_margins_aligns_by_margin_box() {
    let page = Page::new(
        "<div id=line>x<span id=a style='display:inline-block; width:10px; height:8px; margin-top: 6px; vertical-align:top'></span></div>",
        "body { margin: 0 }",
        800.0,
    );
    close(page.rect("a").y, 6.0);
}
