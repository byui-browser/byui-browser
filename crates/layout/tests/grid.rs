//! Grid layout tests: HTML and CSS in, fragment geometry out.
//!
//! The test font is fixed-pitch: at 16px every character advances 8px. Pages
//! set `line-height: 20px`.

use html::{HTMLDocument, NodeID};
use layout::{
    BoxKind, FontMetrics, LayoutBox, LayoutTree, LineFragment, Placement, Size, VerticalMetrics,
    layout_document,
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

struct Page {
    document: HTMLDocument,
    tree: LayoutTree,
}

/// Lays out `html` at 400px wide with no body margin.
fn page(html: &str, css: &str) -> Page {
    let document = html::parse_raw_html(format!("<html><body>{html}</body></html>"));
    let css = format!("body {{ margin: 0; line-height: 20px }} {css}");
    let styles = css::style_document(&document, &[css::parse_stylesheet(&css)]);
    let viewport = Size {
        width: 400.0,
        height: 600.0,
    };
    let tree = layout_document(&document, &styles, viewport, &TestFont);
    Page { document, tree }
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

impl Page {
    fn node(&self, id: &str) -> NodeID {
        self.document.get_element_by_id(id).expect("element")
    }

    fn get(&self, id: &str) -> &LayoutBox {
        find(&self.tree.root, self.node(id)).expect("box")
    }

    /// The border box as `[x, y, width, height]`.
    fn rect(&self, id: &str) -> [f32; 4] {
        let rect = self.get(id).rect;
        [rect.x, rect.y, rect.width, rect.height]
    }

    #[track_caller]
    fn check(&self, expected: &[(&str, [f32; 4])]) {
        for (id, rect) in expected {
            let actual = self.rect(id);
            let close = actual.iter().zip(rect).all(|(a, b)| (a - b).abs() < 0.02);
            assert!(close, "#{id}: expected {rect:?}, got {actual:?}");
        }
    }
}

const TWO: &str = "<div id=g><div id=a></div><div id=b></div></div>";

/// Lays out [`TWO`] with items 10px tall and checks each `(x, width)`.
#[track_caller]
fn check_columns(columns: &str, gap: &str, a: (f32, f32), b: (f32, f32)) {
    page(
        TWO,
        &format!(
            "#g {{ display: grid; grid-template-columns: {columns}; column-gap: {gap} }}
             #g div {{ height: 10px }}"
        ),
    )
    .check(&[("a", [a.0, 0.0, a.1, 10.0]), ("b", [b.0, 0.0, b.1, 10.0])]);
}

#[test]
fn fixed_and_percentage_columns() {
    check_columns("100px 5em", "0", (0.0, 100.0), (100.0, 80.0));
    check_columns("25% 50%", "0", (0.0, 100.0), (100.0, 200.0));
    check_columns("100px 100px", "5%", (0.0, 100.0), (120.0, 100.0));
}

#[test]
fn fr_columns_share_the_space_left_by_gaps_and_fixed_tracks() {
    check_columns("1fr 3fr", "0", (0.0, 100.0), (100.0, 300.0));
    check_columns("1fr 1fr", "20px", (0.0, 190.0), (210.0, 190.0));
    check_columns("100px 1fr", "20px", (0.0, 100.0), (120.0, 280.0));
    // Factors that sum below 1 leave space over.
    check_columns("0.25fr 0.25fr", "0", (0.0, 100.0), (100.0, 100.0));
}

#[test]
fn minmax_and_repeat_columns() {
    check_columns(
        "minmax(100px, 150px) 1fr",
        "0",
        (0.0, 150.0),
        (150.0, 250.0),
    );
    check_columns("minmax(300px, 1fr) 1fr", "0", (0.0, 300.0), (300.0, 100.0));
    check_columns("repeat(2, 1fr)", "0", (0.0, 200.0), (200.0, 200.0));
    check_columns("repeat(2, 30px 1fr)", "0", (0.0, 30.0), (30.0, 170.0));
}

#[test]
fn auto_columns_stretch_past_their_content() {
    check_columns("auto auto", "0", (0.0, 200.0), (200.0, 200.0));
    check_columns("auto 100px", "0", (0.0, 300.0), (300.0, 100.0));
}

#[test]
fn content_sized_columns_follow_the_text() {
    // "aaaa bb" is 56px wide; its longest word is 32px.
    page(
        "<div id=g><div id=a>aaaa bb</div><div id=b>aaaa bb</div><div id=c>x</div></div>",
        "#g { display: grid; grid-template-columns: min-content max-content 1fr }",
    )
    .check(&[
        ("a", [0.0, 0.0, 32.0, 40.0]),
        ("b", [32.0, 0.0, 56.0, 40.0]),
        ("c", [88.0, 0.0, 312.0, 40.0]),
    ]);
}

#[test]
fn fr_columns_are_not_smaller_than_their_content() {
    let html = "<div id=g><div id=a>aaaaaaaaaaaaaaaaaaaaaaaaa</div><div id=b></div></div>";
    let css = "#g { display: grid; width: 300px; grid-template-columns: 1fr 1fr }";
    page(html, css).check(&[
        ("a", [0.0, 0.0, 200.0, 20.0]),
        ("b", [200.0, 0.0, 100.0, 20.0]),
    ]);
    for reset in ["min-width: 0", "overflow: hidden"] {
        page(html, &format!("{css} #a {{ {reset} }}")).check(&[("b", [150.0, 0.0, 150.0, 20.0])]);
    }
}

#[test]
fn spanning_items_grow_the_tracks_they_cover() {
    // 80px of extra space is shared equally: 20 + 40 and 0 + 40.
    page(
        "<div id=g><div id=w></div><div id=a></div><div id=b></div></div>",
        "#g { display: inline-grid; grid-template-columns: auto auto }
         #w { grid-column: span 2; width: 100px; height: 10px }
         #a { width: 20px; height: 10px }",
    )
    .check(&[
        ("a", [0.0, 10.0, 20.0, 10.0]),
        ("b", [60.0, 10.0, 40.0, 10.0]),
    ]);
}

#[test]
fn auto_placement_overflows_into_implicit_rows() {
    page(
        "<div id=g><i id=a></i><i id=b></i><i id=c></i><i id=d></i><i id=e></i></div>",
        "#g { display: grid; grid-template-columns: 100px 100px;
              grid-template-rows: 30px; grid-auto-rows: 40px 50px; gap: 10px 20px }",
    )
    .check(&[
        ("a", [0.0, 0.0, 100.0, 30.0]),
        ("b", [120.0, 0.0, 100.0, 30.0]),
        ("c", [0.0, 40.0, 100.0, 40.0]),
        ("d", [120.0, 40.0, 100.0, 40.0]),
        ("e", [0.0, 90.0, 100.0, 50.0]),
        ("g", [0.0, 0.0, 400.0, 140.0]),
    ]);
}

#[test]
fn column_flow_fills_rows_first() {
    page(
        "<div id=g><i id=a></i><i id=b></i><i id=c></i></div>",
        "#g { display: grid; grid-auto-flow: column; grid-template-rows: 30px 40px;
              grid-auto-columns: 50px }",
    )
    .check(&[
        ("a", [0.0, 0.0, 50.0, 30.0]),
        ("b", [0.0, 30.0, 50.0, 40.0]),
        ("c", [50.0, 0.0, 50.0, 30.0]),
    ]);
}

#[test]
fn rows_fit_their_tallest_item_and_items_stretch() {
    page(
        "<div id=g><div id=a>x</div><div id=b></div></div>",
        "#g { display: grid; grid-template-columns: 1fr 1fr }
         #b { height: 50px } #a { padding: 5px; border: 1px solid; margin: 2px }",
    )
    .check(&[
        ("a", [2.0, 2.0, 196.0, 46.0]),
        ("b", [200.0, 0.0, 200.0, 50.0]),
    ]);
    page(
        "<div id=g><div id=a>x</div></div>",
        "#g { display: grid; height: 100px }
         #a { box-sizing: border-box; padding: 5px; border: 1px solid }",
    )
    .check(&[("a", [0.0, 0.0, 400.0, 100.0])]);
}

#[test]
fn fr_rows_share_a_definite_or_minimum_height() {
    for height in ["height: 200px", "min-height: 200px"] {
        page(
            TWO,
            &format!("#g {{ display: grid; grid-template-rows: 50px 1fr; {height} }}"),
        )
        .check(&[("b", [0.0, 50.0, 400.0, 150.0])]);
    }
    // With no height, `fr` rows grow from their content in proportion.
    page(
        "<div id=g><div id=a>x</div><div id=b></div></div>",
        "#g { display: grid; grid-template-rows: 1fr 2fr }",
    )
    .check(&[
        ("a", [0.0, 0.0, 400.0, 20.0]),
        ("b", [0.0, 20.0, 400.0, 40.0]),
    ]);
}

#[test]
fn percentage_rows_need_a_definite_height() {
    let html = "<div id=g><div id=a>x</div></div>";
    let css = "#g { display: grid; grid-template-rows: 50%;";
    page(html, &format!("{css} }}")).check(&[("a", [0.0, 0.0, 400.0, 20.0])]);
    page(html, &format!("{css} height: 200px }}")).check(&[("a", [0.0, 0.0, 400.0, 100.0])]);
}

#[test]
fn percentage_sizes_resolve_against_the_grid_area() {
    page(
        "<div id=g><div id=a></div><div id=b><div id=c></div></div></div>",
        "#g { display: grid; grid-template-columns: 100px 200px; grid-template-rows: 80px }
         #a { width: 50%; height: 50% } #c { height: 100% }",
    )
    .check(&[
        ("a", [0.0, 0.0, 50.0, 40.0]),
        ("c", [100.0, 0.0, 200.0, 80.0]),
    ]);
}

#[test]
fn text_runs_become_anonymous_items() {
    let css = "#g { display: grid; grid-template-columns: 100px 100px 100px }";
    let mixed = page("<div id=g>one <span id=a>two</span> three</div>", css);
    mixed.check(&[("a", [100.0, 0.0, 100.0, 20.0])]);
    let items = &mixed.get("g").children;
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].kind, BoxKind::AnonymousBlock);
    assert_eq!(items[2].kind, BoxKind::AnonymousBlock);
    assert_eq!(items[2].rect.x, 200.0);

    let only_text = page("<div id=g>text</div>", css);
    assert_eq!(only_text.get("g").children.len(), 1);
    let blank = page("<div id=g> \n </div>", css);
    assert!(blank.get("g").children.is_empty());
}

#[test]
fn broken_image_alt_texts_are_separate_items() {
    let page = page(
        "<div id=g><img alt=one><img alt=two></div>",
        "#g { display: grid; grid-template-columns: 100px 100px }",
    );
    let x: Vec<_> = page.get("g").children.iter().map(|b| b.rect.x).collect();
    assert_eq!(x, [0.0, 100.0]);
}

#[test]
fn inline_children_are_blockified_and_floats_ignored() {
    let page = page(
        "<div id=g><span id=a>x</span><b id=b>y</b></div>",
        "#g { display: grid; grid-template-columns: 100px 100px } #b { float: right }",
    );
    page.check(&[
        ("a", [0.0, 0.0, 100.0, 20.0]),
        ("b", [100.0, 0.0, 100.0, 20.0]),
    ]);
    assert_eq!(page.get("b").placement, Placement::InFlow);
}

#[test]
fn display_contents_children_and_pseudo_elements_are_items() {
    page(
        "<div id=g><div style='display:contents'><i id=a></i><i id=b></i></div></div>",
        "#g { display: grid; grid-template-columns: 50px 50px 50px }
         #g::before { content: 'x' }",
    )
    .check(&[
        ("a", [50.0, 0.0, 50.0, 20.0]),
        ("b", [100.0, 0.0, 50.0, 20.0]),
    ]);
}

#[test]
fn items_contain_their_margins_and_floats() {
    page(
        "<div id=g><div id=a><div id=m></div></div><div id=b><div id=f></div></div></div>",
        "#g { display: grid } #m { margin: 10px 0; height: 5px }
         #f { float: left; width: 10px; height: 30px }",
    )
    .check(&[
        ("a", [0.0, 0.0, 400.0, 25.0]),
        ("b", [0.0, 25.0, 400.0, 30.0]),
    ]);
}

#[test]
fn the_container_keeps_its_own_margins() {
    page(
        "<div id=p></div><div id=g><div id=a></div></div><div id=n></div>",
        "#p, #n { height: 5px } #g { display: grid; margin: 10px 0 20px }
         #a { height: 30px }",
    )
    .check(&[
        ("g", [0.0, 15.0, 400.0, 30.0]),
        ("n", [0.0, 65.0, 400.0, 5.0]),
    ]);
}

#[test]
fn auto_margins_center_an_item() {
    page(
        "<div id=g><div id=a>aaaa</div></div>",
        "#g { display: grid; height: 100px } #a { margin: auto }",
    )
    .check(&[("a", [184.0, 40.0, 32.0, 20.0])]);
}

#[test]
fn inline_grid_shrinks_to_its_tracks() {
    let width = |display: &str, columns: &str| {
        page(
            "<span id=g><i>aaaa bb</i><i>cc</i></span>",
            &format!("#g {{ display: {display}; gap: 10px; grid-template-columns: {columns} }}"),
        )
        .rect("g")[2]
    };
    assert_eq!(width("inline-grid", "30px 40px"), 80.0);
    assert_eq!(width("inline-grid", "auto auto"), 56.0 + 10.0 + 16.0);
    assert_eq!(width("inline-grid", "min-content auto"), 32.0 + 10.0 + 16.0);
    // Both `fr` columns are as wide as the widest needs.
    assert_eq!(width("inline-grid", "1fr 1fr"), 56.0 + 10.0 + 56.0);
    assert_eq!(width("inline grid", "30px 40px"), 80.0);
}

#[test]
fn absolutely_positioned_children_take_no_cell() {
    page(
        "<div id=g><div id=p></div><div id=a></div><div id=s></div></div>",
        "#g { display: grid; position: relative; padding: 5px;
              grid-template-columns: 100px 100px; grid-template-rows: 50px }
         #p { position: absolute; right: 10px; top: 20px; width: 30px; height: 10px }
         #s { position: absolute; width: 7px; height: 7px }",
    )
    .check(&[
        ("a", [5.0, 5.0, 100.0, 50.0]),
        ("p", [360.0, 20.0, 30.0, 10.0]),
        ("s", [5.0, 5.0, 7.0, 7.0]),
    ]);
}

#[test]
fn absolute_descendants_of_items_move_with_their_item() {
    page(
        "<div id=g><i></i><div id=a><div id=p></div></div></div>",
        "#g { display: grid; grid-template-columns: 100px 100px; grid-template-rows: 50px }
         #p { position: absolute; width: 7px; height: 7px }",
    )
    .check(&[("p", [100.0, 0.0, 7.0, 7.0])]);
}

#[test]
fn nested_grids() {
    page(
        "<div id=g><div></div><div id=n><div id=a></div><div id=b>x</div></div></div>",
        "#g { display: grid; grid-template-columns: 100px 1fr; gap: 20px }
         #n { display: grid; grid-template-columns: 1fr 1fr; gap: 10px }",
    )
    .check(&[
        ("n", [120.0, 0.0, 280.0, 20.0]),
        ("a", [120.0, 0.0, 135.0, 20.0]),
        ("b", [265.0, 0.0, 135.0, 20.0]),
    ]);
}

#[test]
fn hit_testing_finds_the_item_under_the_point() {
    let page = page(
        TWO,
        "#g { display: grid; grid-template-columns: 100px 100px; grid-template-rows: 50px;
              gap: 20px }",
    );
    assert_eq!(page.tree.hit_test(50.0, 45.0), Some(page.node("a")));
    assert_eq!(page.tree.hit_test(130.0, 10.0), Some(page.node("b")));
    assert_eq!(page.tree.hit_test(110.0, 10.0), Some(page.node("g")));
}

#[test]
fn explicit_lines_and_spans_place_items() {
    page(
        "<div id=g><i id=a></i><i id=b></i><i id=c></i><i id=d></i></div>",
        "#g { display: grid; grid-template-columns: repeat(3, 100px); grid-auto-rows: 10px }
         #a { grid-column: 2 / 4; grid-row: 1 / span 2 }
         #b { grid-column: 1 / -1; grid-row: 3 }
         #c { grid-column: span 2 }",
    )
    .check(&[
        ("a", [100.0, 0.0, 200.0, 20.0]),
        ("b", [0.0, 20.0, 300.0, 10.0]),
        // `c` finds no two free columns before row 4; `d` follows it.
        ("c", [0.0, 30.0, 200.0, 10.0]),
        ("d", [200.0, 30.0, 100.0, 10.0]),
    ]);
}

#[test]
fn items_locked_to_a_row_or_column_fill_around_placed_items() {
    page(
        "<div id=g><i id=a></i><i id=b></i><i id=c></i></div>",
        "#g { display: grid; grid-template-columns: 50px 50px; grid-auto-rows: 10px }
         #a { grid-row: 1; grid-column: 1 } #b { grid-row: 1 } #c { grid-column: 1 }",
    )
    .check(&[
        ("b", [50.0, 0.0, 50.0, 10.0]),
        ("c", [0.0, 10.0, 50.0, 10.0]),
    ]);
}

#[test]
fn lines_outside_the_explicit_grid_create_implicit_tracks() {
    // Columns: implicit 20, explicit 50, implicit 20, implicit 20.
    page(
        "<div id=g><i id=a></i><i id=b></i></div>",
        "#g { display: grid; grid-template-columns: 50px; grid-auto-columns: 20px;
              grid-auto-rows: 10px }
         #a { grid-column: -3; grid-row: 1 } #b { grid-column: 3; grid-row: 1 }",
    )
    .check(&[
        ("a", [0.0, 0.0, 20.0, 10.0]),
        ("b", [90.0, 0.0, 20.0, 10.0]),
    ]);
}

#[test]
fn unsupported_track_lists_fall_back_to_one_column() {
    page(
        TWO,
        "#g { display: grid; grid-template-columns: repeat(auto-fill, 100px) }
         #g div { height: 10px }",
    )
    .check(&[("b", [0.0, 10.0, 400.0, 10.0])]);
}

#[test]
fn align_items_does_not_affect_grid_items_yet() {
    page(
        "<div id=g><div id=a>x</div></div>",
        "#g { display: grid; height: 100px; align-items: center }",
    )
    .check(&[("a", [0.0, 0.0, 400.0, 100.0])]);
}

/// `justify-items` other than `normal`/`stretch` shrinks an `auto`-width
/// item to its content and positions it in its area.
#[test]
fn justify_items_fits_and_positions_auto_width_items() {
    let rect = |justify: &str| {
        let css = format!(
            "#g {{ display: grid; grid-template-columns: 100px 300px; justify-items: {justify} }}
             #g div {{ height: 10px }} #b {{ width: 60px }}"
        );
        (page(TWO, &css).rect("a"), page(TWO, &css).rect("b"))
    };
    let (a, b) = rect("stretch");
    assert_eq!((a[2], b[0], b[2]), (100.0, 100.0, 60.0));
    let (a, b) = rect("end");
    assert!(a[2] < 100.0, "auto width fits its content: {a:?}");
    assert_eq!(a[0] + a[2], 100.0);
    assert_eq!(b[0], 340.0);
    let (_, b) = rect("center");
    assert_eq!(b[0], 220.0);
    let (_, b) = rect("bogus");
    assert_eq!(b[0], 100.0);
}

#[test]
fn calc_tracks_that_reduce_to_a_length_or_percentage_are_used() {
    page(
        TWO,
        "#g { display: grid; grid-template-columns: calc(20px + 30px) calc(25% * 2) }
         #g div { height: 10px }",
    )
    .check(&[
        ("a", [0.0, 0.0, 50.0, 10.0]),
        ("b", [50.0, 0.0, 200.0, 10.0]),
    ]);
    // A mixed length and percentage is not supported, so the list is ignored.
    page(
        TWO,
        "#g { display: grid; grid-template-columns: calc(10% + 5px) 10px }
         #g div { height: 10px }",
    )
    .check(&[
        ("a", [0.0, 0.0, 400.0, 10.0]),
        ("b", [0.0, 10.0, 400.0, 10.0]),
    ]);
}

#[test]
fn later_gap_declarations_win() {
    let x = |css: &str| {
        let css = format!("#g {{ display: grid; grid-template-columns: 50px 50px; {css} }}");
        page(TWO, &css).rect("b")[0]
    };
    assert_eq!(x("column-gap: 5px; gap: 10px"), 60.0);
    assert_eq!(x("gap: 10px; column-gap: 5px"), 55.0);
    assert_eq!(x("gap: 10px 20px"), 70.0);
}

/// The `gap` shorthand, which now also sets `row-gap` and `column-gap`,
/// still separates flex items, and the later declaration wins.
#[test]
fn flex_gap_follows_the_gap_shorthand_and_its_longhands() {
    let check = |css: &str, b: [f32; 4]| {
        let css = format!("#g {{ display: flex; {css} }} #g div {{ width: 50px; height: 10px }}");
        page(TWO, &css).check(&[("b", b)]);
    };
    check("gap: 10px", [60.0, 0.0, 50.0, 10.0]);
    check("flex-direction: column; gap: 10px", [0.0, 20.0, 50.0, 10.0]);
    check("gap: 10px; column-gap: 30px", [80.0, 0.0, 50.0, 10.0]);
    check("column-gap: 30px; gap: 10px", [60.0, 0.0, 50.0, 10.0]);
    check(
        "flex-direction: column; gap: 5px 30px",
        [0.0, 15.0, 50.0, 10.0],
    );
}

#[test]
fn tracks_before_an_empty_explicit_grid_add_no_track_after_it() {
    page(
        TWO,
        "#g { display: grid; grid-auto-flow: column; grid-auto-rows: 10px;
              grid-auto-columns: 50px }
         #b { grid-row: -2 }",
    )
    .check(&[
        ("g", [0.0, 0.0, 400.0, 10.0]),
        ("b", [50.0, 0.0, 50.0, 10.0]),
    ]);
}

#[test]
fn min_and_max_height_limit_the_height_rows_share() {
    let check = |css: &str, height: f32| {
        let css = format!("#g {{ display: grid; grid-template-rows: 1fr; {css} }}");
        page("<div id=g><div id=a></div></div>", &css).check(&[("a", [0.0, 0.0, 400.0, height])]);
    };
    check("height: 100px; min-height: 200px", 200.0);
    check("height: 100px; max-height: 50px", 50.0);
}

#[test]
fn a_calc_width_is_definite_for_the_grid_and_its_items() {
    page(
        TWO,
        "#g { display: grid; width: calc(100% - 100px); grid-template-columns: 1fr 1fr }",
    )
    .check(&[
        ("g", [0.0, 0.0, 300.0, 0.0]),
        ("a", [0.0, 0.0, 150.0, 0.0]),
        ("b", [150.0, 0.0, 150.0, 0.0]),
    ]);
    // An item's length-only `calc()` width is its minimum contribution even
    // where it clips; one with a percentage acts as `auto` while the tracks
    // are sized, then resolves against the area.
    let check = |width: &str, a: [f32; 4]| {
        let css = format!(
            "#g {{ display: grid; width: 20px; grid-template-columns: auto }}
             #a {{ width: {width}; overflow: hidden; height: 10px }}"
        );
        page(TWO, &css).check(&[("a", a)]);
    };
    check("calc(10px + 20px)", [0.0, 0.0, 30.0, 10.0]);
    check("calc(50% + 10px)", [0.0, 0.0, 20.0, 10.0]);
}

#[test]
fn gap_and_line_shorthands_accept_var() {
    page(
        TWO,
        "#g { --g: 4px 10px; display: grid; grid-template-columns: 50px 50px;
              grid-auto-rows: 10px; gap: var(--g) }
         #b { grid-row: 2 }",
    )
    .check(&[
        ("a", [0.0, 0.0, 50.0, 10.0]),
        ("b", [0.0, 14.0, 50.0, 10.0]),
    ]);
    page(
        TWO,
        "#g { display: grid; grid-template-columns: repeat(3, 50px); grid-auto-rows: 10px }
         #b { --c: 2 / span 2; grid-column: var(--c); grid-row: 1 }",
    )
    .check(&[
        ("a", [0.0, 0.0, 50.0, 10.0]),
        ("b", [50.0, 0.0, 100.0, 10.0]),
    ]);
}
