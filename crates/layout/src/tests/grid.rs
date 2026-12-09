//! Grid layout: track sizing, placement, areas, gaps, alignment, nesting,
//! absolutely positioned items, and paint order.

use super::*;

fn rect(tree: &LayoutTree, document: &HTMLDocument, name: &str) -> crate::Rect {
    box_for(tree, document, name).rect
}

#[test]
fn fr_tracks_share_the_space_left_by_fixed_tracks_and_gaps() {
    let (document, tree) = lay_out(
        "<body><div id='g'><div id='a'></div><div id='b'></div><div id='c'></div></div></body>",
        "body{margin:0} #g{display:grid;grid-template-columns:1fr 2fr 100px;column-gap:10px}",
        400.0,
    );
    let (a, b, c) = (
        rect(&tree, &document, "a"),
        rect(&tree, &document, "b"),
        rect(&tree, &document, "c"),
    );
    assert_close(a.width, 280.0 / 3.0);
    assert_close(b.x, 280.0 / 3.0 + 10.0);
    assert_close(b.width, 560.0 / 3.0);
    assert_close(c.x, 300.0);
    assert_close(c.width, 100.0);
}

#[test]
fn minmax_tracks_grow_to_their_limits_before_flexible_ones() {
    let (document, tree) = lay_out(
        "<body><div id='g'><div id='a'></div><div id='b'></div></div></body>",
        "body{margin:0} #g{display:grid;grid-template-columns:minmax(100px,1fr) minmax(50px,100px)}",
        300.0,
    );
    assert_close(rect(&tree, &document, "a").width, 200.0);
    assert_close(rect(&tree, &document, "b").x, 200.0);
    assert_close(rect(&tree, &document, "b").width, 100.0);
}

#[test]
fn auto_and_min_content_tracks_size_to_their_items() {
    let (document, tree) = lay_out(
        "<body><div id='g'><div id='a'>aaaa bbbb</div><div id='b'>cc dd</div><div id='c'></div></div></body>",
        "body{margin:0} #g{display:grid;grid-template-columns:auto min-content 1fr}",
        400.0,
    );
    let (a, b, c) = (
        rect(&tree, &document, "a"),
        rect(&tree, &document, "b"),
        rect(&tree, &document, "c"),
    );
    assert_close(a.width, 72.0);
    assert_close(b.x, 72.0);
    assert_close(b.width, 16.0);
    assert_close(c.x, 88.0);
    assert_close(c.width, 312.0);
    // The min-content column wraps its text onto two lines.
    assert_close(b.height, 2.0 * LINE);
}

#[test]
fn auto_tracks_stretch_into_leftover_space() {
    let (document, tree) = lay_out(
        "<body><div id='g'><div id='a'>aaaa bbbb</div><div id='b'>cc dd</div></div></body>",
        "body{margin:0} #g{display:grid;grid-template-columns:auto auto}",
        400.0,
    );
    assert_close(rect(&tree, &document, "a").width, 216.0);
    assert_close(rect(&tree, &document, "b").x, 216.0);
    assert_close(rect(&tree, &document, "b").width, 184.0);
}

#[test]
fn flexible_columns_do_not_shrink_below_their_items_min_content() {
    let (document, tree) = lay_out(
        "<body><div id='g'><div id='a'>aaaaaaaaaaaa</div><div id='b'></div></div></body>",
        "body{margin:0} #g{display:grid;grid-template-columns:1fr 1fr;width:100px}",
        400.0,
    );
    // 12 characters are 96px of min-content; the other column gets 4px.
    assert_close(rect(&tree, &document, "a").width, 96.0);
    assert_close(rect(&tree, &document, "b").width, 4.0);
}

#[test]
fn spanning_items_skip_holes_unless_dense() {
    let markup =
        "<body><div id='g'><div id='a'></div><div id='b'></div><div id='c'></div></div></body>";
    let base = "body{margin:0} #g{display:grid;grid-template-columns:repeat(3,50px)} \
                #g>div{height:20px} #a,#b{grid-column:span 2}";
    let (document, tree) = lay_out(markup, base, 400.0);
    assert_close(rect(&tree, &document, "b").y, 20.0);
    assert_close(rect(&tree, &document, "c").x, 100.0);
    assert_close(rect(&tree, &document, "c").y, 20.0);
    let (document, tree) = lay_out(markup, &format!("{base} #g{{grid-auto-flow:dense}}"), 400.0);
    assert_close(rect(&tree, &document, "c").x, 100.0);
    assert_close(rect(&tree, &document, "c").y, 0.0);
    assert_close(rect(&tree, &document, "a").width, 100.0);
}

#[test]
fn column_flow_fills_rows_first() {
    let (document, tree) = lay_out(
        "<body><div id='g'><div id='a'></div><div id='b'></div><div id='c'></div></div></body>",
        "body{margin:0} #g{display:grid;grid-template-rows:20px 20px;grid-auto-flow:column;\
         grid-auto-columns:30px}",
        400.0,
    );
    assert_close(rect(&tree, &document, "b").x, 0.0);
    assert_close(rect(&tree, &document, "b").y, 20.0);
    assert_close(rect(&tree, &document, "c").x, 30.0);
    assert_close(rect(&tree, &document, "c").y, 0.0);
}

#[test]
fn named_areas_place_items_regardless_of_source_order() {
    let (document, tree) = lay_out(
        "<body><div id='g'><div id='f'></div><div id='m'></div><div id='n'></div><div id='h'></div></div></body>",
        "body{margin:0} #g{display:grid;height:200px;grid-template-columns:100px 1fr;\
         grid-template-rows:30px 1fr 20px;\
         grid-template-areas:'head head' 'nav main' 'foot foot'} \
         #h{grid-area:head} #n{grid-area:nav} #m{grid-area:main} #f{grid-area:foot}",
        500.0,
    );
    let header = rect(&tree, &document, "h");
    assert_eq!(
        (header.x, header.y, header.width, header.height),
        (0.0, 0.0, 500.0, 30.0)
    );
    let main = rect(&tree, &document, "m");
    assert_eq!(
        (main.x, main.y, main.width, main.height),
        (100.0, 30.0, 400.0, 150.0)
    );
    let nav = rect(&tree, &document, "n");
    assert_eq!((nav.x, nav.width), (0.0, 100.0));
    assert_close(rect(&tree, &document, "f").y, 180.0);
}

#[test]
fn grid_template_shorthand_sets_areas_rows_and_columns() {
    let (document, tree) = lay_out(
        "<body><div id='g'><div id='a'></div><div id='b'></div></div></body>",
        "body{margin:0} #g{display:grid;grid-template:\"x y\" 40px \"z z\" 10px / 60px 1fr} \
         #a{grid-area:z} #b{grid-area:y}",
        300.0,
    );
    let a = rect(&tree, &document, "a");
    assert_eq!((a.x, a.y, a.width, a.height), (0.0, 40.0, 300.0, 10.0));
    let b = rect(&tree, &document, "b");
    assert_eq!((b.x, b.y, b.width, b.height), (60.0, 0.0, 240.0, 40.0));
}

#[test]
fn line_numbers_negative_lines_and_named_lines_place_items() {
    let (document, tree) = lay_out(
        "<body><div id='g'><div id='a'></div><div id='b'></div><div id='c'></div></div></body>",
        "body{margin:0} #g{display:grid;grid-template-columns:[s] 50px [mid] 50px [e];\
         grid-auto-rows:10px} #a{grid-column:1 / -1} #b{grid-column:mid / e} \
         #c{grid-row:3;grid-column:s}",
        300.0,
    );
    assert_close(rect(&tree, &document, "a").width, 100.0);
    assert_close(rect(&tree, &document, "b").x, 50.0);
    assert_close(rect(&tree, &document, "b").y, 10.0);
    assert_close(rect(&tree, &document, "c").x, 0.0);
    assert_close(rect(&tree, &document, "c").y, 20.0);
}

#[test]
fn gaps_separate_rows_and_columns() {
    let (document, tree) = lay_out(
        "<body><div id='g'><div id='a'></div><div id='b'></div><div id='c'></div></div></body>",
        "body{margin:0} #g{display:grid;gap:10px 20px;grid-template-columns:50px 50px} \
         #g>div{height:15px}",
        300.0,
    );
    assert_close(rect(&tree, &document, "b").x, 70.0);
    assert_close(rect(&tree, &document, "c").y, 25.0);
    assert_close(box_for(&tree, &document, "g").rect.height, 40.0);
    // The legacy name works too.
    let (document, tree) = lay_out(
        "<body><div id='g'><div id='a'></div><div id='b'></div></div></body>",
        "body{margin:0} #g{display:grid;grid-gap:7px;grid-template-columns:50px 50px}",
        300.0,
    );
    assert_close(rect(&tree, &document, "b").x, 57.0);
}

#[test]
fn auto_fill_repeats_as_many_tracks_as_fit_and_auto_fit_collapses_empty_ones() {
    let markup = "<body><div id='g'><div id='a'></div><div id='b'></div></div></body>";
    let (document, tree) = lay_out(
        markup,
        "body{margin:0} #g{display:grid;grid-template-columns:repeat(auto-fill,minmax(100px,1fr))}",
        450.0,
    );
    assert_close(rect(&tree, &document, "a").width, 112.5);
    assert_close(rect(&tree, &document, "b").x, 112.5);
    let (document, tree) = lay_out(
        markup,
        "body{margin:0} #g{display:grid;grid-template-columns:repeat(auto-fit,minmax(100px,1fr))}",
        450.0,
    );
    assert_close(rect(&tree, &document, "a").width, 225.0);
    assert_close(rect(&tree, &document, "b").x, 225.0);
}

#[test]
fn self_alignment_and_content_distribution_position_items() {
    let (document, tree) = lay_out(
        "<body><div id='g'><div id='a'></div><div id='b'></div><div id='c'></div></div></body>",
        "body{margin:0} #g{display:grid;width:300px;grid-template-columns:100px 100px;\
         grid-template-rows:50px;justify-items:center;align-items:end;justify-content:center} \
         #g>div{width:20px;height:10px} #b{place-self:start end} #g>#c{grid-row:1;grid-column:2;\
         justify-self:stretch;align-self:stretch;width:auto;height:auto}",
        400.0,
    );
    let a = rect(&tree, &document, "a");
    assert_eq!((a.x, a.y), (90.0, 40.0));
    let b = rect(&tree, &document, "b");
    assert_eq!((b.x, b.y), (130.0, 50.0));
    let c = rect(&tree, &document, "c");
    assert_eq!((c.x, c.y, c.width, c.height), (150.0, 0.0, 100.0, 50.0));
}

#[test]
fn items_stretch_to_their_row_and_auto_margins_center_them() {
    let (document, tree) = lay_out(
        "<body><div id='g'><div id='a'>x</div><div id='b'>y<br>y</div><div id='c'>z</div></div></body>",
        "body{margin:0} #g{display:grid;grid-template-columns:100px 100px 100px} \
         #c{margin:auto}",
        400.0,
    );
    assert_close(rect(&tree, &document, "a").height, 2.0 * LINE);
    let c = rect(&tree, &document, "c");
    assert_close(c.width, 8.0);
    assert_close(c.x, 246.0);
    assert_close(c.y, LINE / 2.0);
}

#[test]
fn flexible_rows_fill_the_containers_min_height() {
    let (document, tree) = lay_out(
        "<body><div id='g'><div id='a'></div><div id='b'></div><div id='c'></div></div></body>",
        "body{margin:0} #g{display:grid;min-height:300px;grid-template-rows:auto 1fr auto} \
         #a,#c{height:20px}",
        400.0,
    );
    assert_close(rect(&tree, &document, "b").y, 20.0);
    assert_close(rect(&tree, &document, "b").height, 260.0);
    assert_close(rect(&tree, &document, "c").y, 280.0);
}

#[test]
fn inline_grids_and_grids_in_flex_rows_shrink_to_their_tracks() {
    let (document, tree) = lay_out(
        "<body><span id='g'><span id='a'>a</span><span id='b'>b</span></span>\
         <div id='f'><div id='h'><div id='c'>aaaa</div><div id='d'>bb</div></div></div></body>",
        "body{margin:0} #g{display:inline-grid;grid-template-columns:50px 70px;column-gap:10px} \
         #f{display:flex} #h{display:grid;grid-auto-flow:column;column-gap:5px}",
        600.0,
    );
    assert_close(box_for(&tree, &document, "g").rect.width, 130.0);
    assert_close(rect(&tree, &document, "b").x, 60.0);
    // The nested grid's max-content width is 32 + 5 + 16.
    assert_close(box_for(&tree, &document, "h").rect.width, 53.0);
    assert_close(rect(&tree, &document, "d").x, 37.0);
}

#[test]
fn nested_grids_lay_out_inside_their_grid_area() {
    let (document, tree) = lay_out(
        "<body><div id='g'><div id='i'><div id='a'></div><div id='b'></div></div></div></body>",
        "body{margin:0} #g{display:grid;grid-template-columns:100px 200px;padding-left:10px} \
         #i{grid-column:2;display:grid;grid-template-columns:1fr 1fr} #i>div{height:5px}",
        400.0,
    );
    assert_close(rect(&tree, &document, "i").x, 110.0);
    assert_close(rect(&tree, &document, "a").x, 110.0);
    assert_close(rect(&tree, &document, "b").x, 210.0);
    assert_close(rect(&tree, &document, "b").width, 100.0);
}

#[test]
fn absolutely_positioned_children_use_their_grid_area() {
    let (document, tree) = lay_out(
        "<body><div id='g'><div id='a'></div><div id='p'></div></div></body>",
        "body{margin:0} #g{position:relative;display:grid;grid-template-columns:100px 100px;\
         grid-template-rows:40px 60px} #p{position:absolute;grid-column:2 / 3;grid-row:2 / 3;\
         top:5px;left:5px;right:0;bottom:0}",
        400.0,
    );
    let p = rect(&tree, &document, "p");
    assert_eq!((p.x, p.y, p.width, p.height), (105.0, 45.0, 95.0, 55.0));
}

#[test]
fn overlapping_items_paint_atomically_in_order_and_by_z_index() {
    let markup = "<body><div id='g'><div id='a'>aa</div><div id='b'>bb</div></div></body>";
    let base = "body{margin:0} #g{display:grid} #a,#b{grid-area:1/1}";
    let order = |css: &str| {
        let (document, tree) = lay_out(markup, css, 300.0);
        let a = id(&document, "a");
        let b = id(&document, "b");
        tree.paint_order()
            .into_iter()
            .filter_map(|item| match item {
                PaintItem::BoxDecorations(layout_box) if layout_box.node == Some(a) => {
                    Some("box a".to_owned())
                }
                PaintItem::BoxDecorations(layout_box) if layout_box.node == Some(b) => {
                    Some("box b".to_owned())
                }
                PaintItem::Text(text) => Some(format!("text {}", text.text)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(order(base), ["box a", "text aa", "box b", "text bb"]);
    assert_eq!(
        order(&format!("{base} #a{{z-index:1}}")),
        ["box b", "text bb", "box a", "text aa"]
    );
    assert_eq!(
        order(&format!("{base} #a{{order:2}}")),
        ["box b", "text bb", "box a", "text aa"]
    );
}

#[test]
fn text_only_grid_containers_form_one_anonymous_item() {
    let (document, tree) = lay_out(
        "<body><div id='g'>hello</div></body>",
        "body{margin:0} #g{display:grid;grid-template-columns:50px;justify-content:end;width:200px}",
        400.0,
    );
    let grid = box_for(&tree, &document, "g");
    assert_eq!(grid.children.len(), 1);
    assert_close(grid.children[0].rect.x, 150.0);
    assert_close(grid.children[0].rect.width, 50.0);
}

#[test]
fn percentages_inside_resolve_against_the_max_height_clamped_height() {
    // Google's logo area: a 100%-tall item capped by max-height, centered
    // by an auto top margin, with a percentage-tall spacer inside.
    let (document, tree) = lay_out(
        "<body><div id='g'><div id='i'><div id='s'></div></div></div></body>",
        "body{margin:0} #g{display:grid;height:240px;grid-template-rows:minmax(0,1fr)} \
         #i{height:100%;max-height:230px;margin-top:auto} #s{height:calc(100% - 200px)}",
        400.0,
    );
    let item = rect(&tree, &document, "i");
    assert_eq!((item.y, item.height), (10.0, 230.0));
    assert_close(rect(&tree, &document, "s").height, 30.0);
}

#[test]
fn images_with_percentage_max_width_shrink_with_a_centered_item() {
    let (document, tree) = lay_out(
        "<body><div id='g'><div id='i'><svg id='m' width='500' height='200'></svg></div></div></body>",
        "body{margin:0} #g{display:grid;justify-items:center;width:300px} \
         #m{max-width:100%;display:block}",
        400.0,
    );
    let item = rect(&tree, &document, "i");
    assert_eq!((item.x, item.width), (0.0, 300.0));
    assert_close(rect(&tree, &document, "m").width, 300.0);
}
