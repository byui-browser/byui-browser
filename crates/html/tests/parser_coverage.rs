//! Coverage for the HTML parser's raw-text handling, comments, quoted
//! attributes, literal `<`, and implied table/auto-closing tree construction.

use html::{HTMLDocument, Namespace, NodeID, NodeKind, parse_raw_html};

fn parse(source: &str) -> HTMLDocument {
    parse_raw_html(source.to_owned())
}

fn first_element(document: &HTMLDocument, name: &str) -> Option<NodeID> {
    document
        .get_nodes()
        .iter()
        .position(|node| {
            matches!(node.get_kind(), NodeKind::Element(element) if element.get_name() == name)
        })
        .map(NodeID::new)
}

fn count(document: &HTMLDocument, name: &str) -> usize {
    document
        .get_nodes()
        .iter()
        .filter(|node| matches!(node.get_kind(), NodeKind::Element(e) if e.get_name() == name))
        .count()
}

fn text_of(document: &HTMLDocument, name: &str) -> Option<String> {
    document.text_content(first_element(document, name)?)
}

fn shape(document: &HTMLDocument, id: NodeID) -> String {
    let node = document.get_node(id).unwrap();
    match node.get_kind() {
        NodeKind::Element(element) => {
            let children: Vec<String> = node
                .get_children()
                .iter()
                .map(|child| shape(document, *child))
                .collect();
            if children.is_empty() {
                element.get_name().to_owned()
            } else {
                format!("{}({})", element.get_name(), children.join(" "))
            }
        }
        NodeKind::Text(_) => "#text".to_owned(),
        NodeKind::Comment(_) => "#comment".to_owned(),
        _ => "#other".to_owned(),
    }
}

fn shape_of(source: &str, name: &str) -> String {
    let document = parse(source);
    let id = first_element(&document, name).expect("element present");
    shape(&document, id)
}

fn attribute(document: &HTMLDocument, element: &str, name: &str) -> Option<String> {
    let id = first_element(document, element)?;
    let NodeKind::Element(data) = document.get_node(id)?.get_kind() else {
        return None;
    };
    data.get_attributes()
        .iter()
        .find(|a| a.get_name() == name)
        .map(|a| a.get_value().clone())
}

// ---- raw text / RCDATA -------------------------------------------------

#[test]
fn every_raw_text_element_keeps_markup_as_text() {
    for name in [
        "script", "style", "xmp", "iframe", "noembed", "noframes", "noscript",
    ] {
        let source = format!("<{name}><b>&amp;</b></{name}><i>x</i>");
        let document = parse(&source);
        assert_eq!(
            text_of(&document, name).as_deref(),
            Some("<b>&amp;</b>"),
            "<{name}> is raw text"
        );
        assert_eq!(count(&document, "b"), 0, "<{name}> holds no markup");
        assert_eq!(
            count(&document, "i"),
            1,
            "content after </{name}> is parsed"
        );
    }
}

#[test]
fn escapable_raw_text_elements_decode_references_but_not_markup() {
    for name in ["title", "textarea"] {
        let document = parse(&format!("<{name}>&lt;b&gt; &amp; <i>x</i></{name}>"));
        assert_eq!(text_of(&document, name).as_deref(), Some("<b> & <i>x</i>"));
        assert_eq!(count(&document, "i"), 0);
    }
}

#[test]
fn empty_raw_text_element_has_no_text_child() {
    let document = parse("<script></script><style></style><title></title>");
    for name in ["script", "style", "title"] {
        let id = first_element(&document, name).unwrap();
        assert!(document.get_node(id).unwrap().get_children().is_empty());
    }
}

#[test]
fn raw_text_end_tag_accepts_each_delimiter() {
    for end in [
        "</script>",
        "</script >",
        "</script/>",
        "</script\t>",
        "</script\n>",
        "</SCRIPT>",
    ] {
        let document = parse(&format!("<script>x{end}<p>y</p>"));
        assert_eq!(
            text_of(&document, "script").as_deref(),
            Some("x"),
            "{end:?}"
        );
        assert_eq!(text_of(&document, "p").as_deref(), Some("y"), "{end:?}");
    }
}

#[test]
fn raw_text_end_tag_prefix_with_wrong_name_does_not_close() {
    let document = parse("<script>a</scriptx>b</script>c");
    assert_eq!(
        text_of(&document, "script").as_deref(),
        Some("a</scriptx>b")
    );
    let document = parse("<style>a</sty>b</style>");
    assert_eq!(text_of(&document, "style").as_deref(), Some("a</sty>b"));
    let document = parse("<script>a</");
    assert_eq!(text_of(&document, "script").as_deref(), Some("a</"));
}

#[test]
fn raw_text_end_tag_at_eof_without_closing_angle_runs_to_the_end() {
    let document = parse("<script>a</script");
    assert_eq!(text_of(&document, "script").as_deref(), Some("a"));
    let document = parse("<script>a</script foo=\"bar\"");
    assert_eq!(text_of(&document, "script").as_deref(), Some("a"));
}

#[test]
fn text_only_elements_inside_svg_are_not_raw_text() {
    let document = parse("<svg><style><b>x</b></style></svg>");
    assert_eq!(count(&document, "b"), 1);
    let style = first_element(&document, "style").unwrap();
    let NodeKind::Element(data) = document.get_node(style).unwrap().get_kind() else {
        panic!()
    };
    assert_eq!(*data.get_namespace(), Namespace::Svg);
}

#[test]
fn svg_and_math_namespaces_propagate_to_descendants() {
    let document = parse("<svg><g><circle/></g></svg><math><mi>x</mi></math><p></p>");
    let ns = |name: &str| {
        let id = first_element(&document, name).unwrap();
        let NodeKind::Element(data) = document.get_node(id).unwrap().get_kind() else {
            panic!()
        };
        *data.get_namespace()
    };
    assert_eq!(ns("svg"), Namespace::Svg);
    assert_eq!(ns("g"), Namespace::Svg);
    assert_eq!(ns("circle"), Namespace::Svg);
    assert_eq!(ns("math"), Namespace::MathMl);
    assert_eq!(ns("p"), Namespace::Html);
}

// ---- comments, doctype, markup declarations ----------------------------

#[test]
fn comment_contents_are_preserved_verbatim() {
    let document = parse("<!--a<b>c--><p>x</p>");
    assert!(
        document
            .get_nodes()
            .iter()
            .any(|n| matches!(n.get_kind(), NodeKind::Comment(text) if text == "a<b>c"))
    );
    assert_eq!(count(&document, "b"), 0);
}

#[test]
fn unterminated_comment_runs_to_end_of_input() {
    let document = parse("<p>a</p><!-- never closed <b>x</b>");
    assert!(document.get_nodes().iter().any(
        |n| matches!(n.get_kind(), NodeKind::Comment(text) if text == " never closed <b>x</b>")
    ));
    assert_eq!(count(&document, "b"), 0);
}

#[test]
fn empty_comment_is_allowed_and_nests_in_the_open_element() {
    let document = parse("<div><!----></div>");
    let div = first_element(&document, "div").unwrap();
    assert_eq!(shape(&document, div), "div(#comment)");
}

#[test]
fn doctype_is_attached_to_the_root_and_unknown_declarations_are_ignored() {
    let document = parse("<!DOCTYPE html><!ELEMENT x><?php echo ?><p>a</p>");
    let root = document.get_node(*document.get_root()).unwrap();
    assert!(root.get_children().iter().any(|c| matches!(
        document.get_node(*c).unwrap().get_kind(),
        NodeKind::Doctype(_)
    )));
    assert_eq!(count(&document, "p"), 1);
    assert_eq!(count(&document, "element"), 0);
}

// ---- quoted `>` in attributes -----------------------------------------

#[test]
fn quoted_greater_than_with_whitespace_around_equals() {
    let document = parse("<a title = \"x>y\" id='k>'>t</a>");
    assert_eq!(attribute(&document, "a", "title").as_deref(), Some("x>y"));
    assert_eq!(attribute(&document, "a", "id").as_deref(), Some("k>"));
    assert_eq!(text_of(&document, "a").as_deref(), Some("t"));
}

#[test]
fn unclosed_quote_falls_back_to_first_greater_than() {
    let document = parse("<a title=\"oops>text</a>");
    assert_eq!(count(&document, "a"), 1);
    assert!(attribute(&document, "a", "title").is_some());
}

#[test]
fn unterminated_tag_is_text() {
    let document = parse("<p>a</p><div class=\"x\"");
    let root = document.get_node(*document.get_root()).unwrap();
    let last = *root.get_children().last().unwrap();
    assert!(matches!(
        document.get_node(last).unwrap().get_kind(),
        NodeKind::Text(t) if t == "<div class=\"x\""
    ));
    assert_eq!(count(&document, "div"), 0);
}

#[test]
fn unquoted_and_valueless_attributes() {
    let document = parse("<input disabled value=a&amp;b data-x=1>");
    assert_eq!(
        attribute(&document, "input", "disabled").as_deref(),
        Some("")
    );
    assert_eq!(
        attribute(&document, "input", "value").as_deref(),
        Some("a&b")
    );
    assert_eq!(
        attribute(&document, "input", "data-x").as_deref(),
        Some("1")
    );
}

#[test]
fn attribute_names_are_lowercased() {
    let document = parse("<DIV CLASS=\"A B\">x</DIV>");
    assert_eq!(attribute(&document, "div", "class").as_deref(), Some("A B"));
}

// ---- literal `<` -------------------------------------------------------

#[test]
fn less_than_followed_by_non_markup_is_text() {
    for (source, expected) in [
        ("<p>1 < 2</p>", "1 < 2"),
        ("<p>a<1</p>", "a<1"),
        ("<p>a<</p>", "a<"),
        ("<p>a< b</p>", "a< b"),
        ("<p>x<=y</p>", "x<=y"),
    ] {
        assert_eq!(
            text_of(&parse(source), "p").as_deref(),
            Some(expected),
            "{source}"
        );
    }
}

#[test]
fn trailing_less_than_at_end_of_input_is_text() {
    let document = parse("<p>a</p><");
    let root = document.get_node(*document.get_root()).unwrap();
    let last = *root.get_children().last().unwrap();
    assert!(matches!(
        document.get_node(last).unwrap().get_kind(),
        NodeKind::Text(t) if t == "<"
    ));
}

#[test]
fn decoded_less_than_never_becomes_markup() {
    let document = parse("<p>&lt;b&gt;x&lt;/b&gt;</p>");
    assert_eq!(count(&document, "b"), 0);
    assert_eq!(text_of(&document, "p").as_deref(), Some("<b>x</b>"));
}

#[test]
fn empty_tag_name_is_ignored() {
    let document = parse("<p>a</p><//><p>b</p>");
    assert_eq!(count(&document, "p"), 2);
}

#[test]
fn unmatched_end_tag_is_ignored() {
    let document = parse("<div>a</span>b</div>");
    assert_eq!(text_of(&document, "div").as_deref(), Some("ab"));
}

// ---- implied tbody / tr / colgroup -------------------------------------

#[test]
fn td_directly_in_table_implies_tbody_and_tr() {
    assert_eq!(
        shape_of("<table><td>x</table>", "table"),
        "table(tbody(tr(td(#text))))"
    );
    assert_eq!(
        shape_of("<table><th>x</table>", "table"),
        "table(tbody(tr(th(#text))))"
    );
}

#[test]
fn td_in_existing_row_group_implies_only_tr() {
    assert_eq!(
        shape_of("<table><thead><td>x</table>", "table"),
        "table(thead(tr(td(#text))))"
    );
    assert_eq!(
        shape_of("<table><tfoot><th>x</table>", "table"),
        "table(tfoot(tr(th(#text))))"
    );
}

#[test]
fn consecutive_rows_share_one_implied_tbody() {
    assert_eq!(
        shape_of("<table><tr><td>a<tr><td>b<tr><td>c</table>", "table"),
        "table(tbody(tr(td(#text)) tr(td(#text)) tr(td(#text))))"
    );
}

#[test]
fn tr_after_explicit_tbody_does_not_add_another() {
    assert_eq!(
        shape_of("<table><tbody><tr><td>a</table>", "table"),
        "table(tbody(tr(td(#text))))"
    );
}

#[test]
fn col_directly_in_table_implies_colgroup() {
    assert_eq!(
        shape_of("<table><col><col></table>", "table"),
        "table(colgroup(col col))"
    );
}

#[test]
#[ignore = "bug: an implied or unclosed <colgroup> stays open, so a following <tr> or row group nests inside it instead of closing it"]
fn rows_after_an_implied_colgroup_are_not_nested_in_it() {
    assert_eq!(
        shape_of("<table><col><col><tr><td>a</table>", "table"),
        "table(colgroup(col col) tbody(tr(td(#text))))"
    );
    assert_eq!(
        shape_of("<table><colgroup><col><tbody><tr><td>a</table>", "table"),
        "table(colgroup(col) tbody(tr(td(#text))))"
    );
}

#[test]
fn col_inside_explicit_colgroup_adds_nothing() {
    assert_eq!(
        shape_of(
            "<table><colgroup><col><col></colgroup><tr><td>a</table>",
            "table"
        ),
        "table(colgroup(col col) tbody(tr(td(#text))))"
    );
}

#[test]
fn caption_closes_open_cell_row_and_group() {
    assert_eq!(
        shape_of("<table><tr><td>a<caption>c</table>", "table"),
        "table(tbody(tr(td(#text))) caption(#text))"
    );
}

#[test]
fn row_group_tags_close_each_other() {
    assert_eq!(
        shape_of(
            "<table><thead><tr><th>h<tbody><tr><td>b<tfoot><tr><td>f</table>",
            "table"
        ),
        "table(thead(tr(th(#text))) tbody(tr(td(#text))) tfoot(tr(td(#text))))"
    );
}

#[test]
fn cell_closes_previous_cell_but_not_through_a_row() {
    assert_eq!(
        shape_of("<table><tr><td>a<th>b<td>c</table>", "table"),
        "table(tbody(tr(td(#text) th(#text) td(#text))))"
    );
}

#[test]
fn nested_table_row_does_not_close_outer_cell() {
    assert_eq!(
        shape_of(
            "<table><tr><td><table><tr><td>in</table><td>next</table>",
            "table"
        ),
        "table(tbody(tr(td(table(tbody(tr(td(#text))))) td(#text))))"
    );
}

#[test]
fn nested_table_group_tags_stay_inside_the_inner_table() {
    assert_eq!(
        shape_of(
            "<table><tr><td><table><thead><tr><td>i<tbody><tr><td>j</table></table>",
            "table"
        ),
        "table(tbody(tr(td(table(thead(tr(td(#text))) tbody(tr(td(#text))))))))"
    );
}

#[test]
fn caption_contents_can_hold_a_nested_table() {
    assert_eq!(
        shape_of(
            "<table><caption><table><tr><td>x</table></caption></table>",
            "table"
        ),
        "table(caption(table(tbody(tr(td(#text))))))"
    );
}

#[test]
fn table_start_tag_closes_open_paragraph_but_not_inside_a_cell() {
    let document = parse("<p>a<table><tr><td>x</table>");
    let root = *document.get_root();
    let table = first_element(&document, "table").unwrap();
    assert_eq!(document.get_node(table).unwrap().get_parent(), Some(root));

    let document = parse("<table><tr><td><p>a<table><tr><td>y</table></table>");
    let outer = first_element(&document, "table").unwrap();
    assert_eq!(
        shape(&document, outer),
        "table(tbody(tr(td(p(#text) table(tbody(tr(td(#text))))))))"
    );
}

#[test]
fn empty_table_has_no_implied_children() {
    assert_eq!(shape_of("<table></table>", "table"), "table");
}

// ---- p / li / dt / dd / option / optgroup ------------------------------

#[test]
fn every_block_start_closes_an_open_paragraph() {
    for tag in [
        "address",
        "article",
        "aside",
        "blockquote",
        "center",
        "details",
        "dialog",
        "dir",
        "div",
        "dl",
        "fieldset",
        "figcaption",
        "figure",
        "footer",
        "form",
        "h1",
        "h6",
        "header",
        "hgroup",
        "hr",
        "listing",
        "main",
        "menu",
        "nav",
        "ol",
        "p",
        "pre",
        "search",
        "section",
        "summary",
        "table",
        "ul",
        "xmp",
    ] {
        let document = parse(&format!("<p>a<{tag}>b"));
        let paragraph = first_element(&document, "p").unwrap();
        let after = first_element(&document, tag).unwrap();
        assert_ne!(
            document.get_node(after).unwrap().get_parent(),
            Some(paragraph),
            "<{tag}> must not nest inside <p>"
        );
    }
}

#[test]
fn inline_start_does_not_close_paragraph() {
    assert_eq!(
        shape_of("<p>a<span>b</span><b>c</b></p>", "p"),
        "p(#text span(#text) b(#text))"
    );
}

#[test]
fn paragraph_close_is_bounded_by_buttons_and_scope_elements() {
    assert_eq!(
        shape_of("<p><button><div>x</div></button></p>", "p"),
        "p(button(div(#text)))"
    );
    assert_eq!(
        shape_of("<p><table><tr><td><div>x</div></table>", "td"),
        "td(div(#text))"
    );
    for boundary in ["object", "marquee", "template", "applet"] {
        let document = parse(&format!("<p><{boundary}><div>x</div></{boundary}>"));
        let paragraph = first_element(&document, "p").unwrap();
        let div = first_element(&document, "div").unwrap();
        let wrapper = first_element(&document, boundary).unwrap();
        assert_eq!(document.get_node(div).unwrap().get_parent(), Some(wrapper));
        assert_eq!(
            document.get_node(wrapper).unwrap().get_parent(),
            Some(paragraph)
        );
    }
}

#[test]
fn li_closes_previous_li_but_nested_lists_bound_the_search() {
    assert_eq!(
        shape_of("<ul><li>a<li>b<ol><li>c<li>d</ol><li>e</ul>", "ul"),
        "ul(li(#text) li(#text ol(li(#text) li(#text))) li(#text))"
    );
}

#[test]
fn li_inside_a_div_inside_li_still_closes_the_outer_li() {
    assert_eq!(
        shape_of("<ul><li>a<div>b<li>c</div></ul>", "ul"),
        "ul(li(#text div(#text)) li(#text))"
    );
}

#[test]
fn li_closes_open_paragraph_and_menu_dir_bound_scope() {
    assert_eq!(
        shape_of("<ul><li><p>a<li>b</ul>", "ul"),
        "ul(li(p(#text)) li(#text))"
    );
    assert_eq!(
        shape_of("<ul><li>a<menu><li>b</menu><li>c</ul>", "ul"),
        "ul(li(#text menu(li(#text))) li(#text))"
    );
    assert_eq!(
        shape_of("<ul><li>a<dir><li>b</dir></ul>", "ul"),
        "ul(li(#text dir(li(#text))))"
    );
}

#[test]
fn dt_dd_close_each_other_and_dl_bounds_the_search() {
    assert_eq!(
        shape_of("<dl><dt>a<dd>b<dd>c<dt>d</dl>", "dl"),
        "dl(dt(#text) dd(#text) dd(#text) dt(#text))"
    );
    assert_eq!(
        shape_of("<dl><dd>a<dl><dt>b</dl><dt>c</dl>", "dl"),
        "dl(dd(#text dl(dt(#text))) dt(#text))"
    );
}

#[test]
fn dt_without_dl_still_closes_siblings() {
    let document = parse("<div><dt>a<dd>b</div>");
    let div = first_element(&document, "div").unwrap();
    assert_eq!(shape(&document, div), "div(dt(#text) dd(#text))");
}

#[test]
fn option_and_optgroup_auto_close() {
    assert_eq!(
        shape_of("<select><option>a<option>b</select>", "select"),
        "select(option(#text) option(#text))"
    );
    assert_eq!(
        shape_of(
            "<select><optgroup><option>a<optgroup><option>b</select>",
            "select"
        ),
        "select(optgroup(option(#text)) optgroup(option(#text)))"
    );
    assert_eq!(
        shape_of(
            "<select><optgroup><option>a<option>b</optgroup></select>",
            "select"
        ),
        "select(optgroup(option(#text) option(#text)))"
    );
}

#[test]
fn option_does_not_close_unrelated_current_node() {
    assert_eq!(
        shape_of("<select><option><b>x<option>y</select>", "select"),
        "select(option(b(#text option(#text))))"
    );
}

#[test]
fn void_and_self_closing_elements_are_not_pushed() {
    assert_eq!(
        shape_of("<div><br><img src=a><hr>t</div>", "div"),
        "div(br img hr #text)"
    );
    assert_eq!(shape_of("<div><span/>t</div>", "div"), "div(span #text)");
}

#[test]
fn end_tag_closes_all_inner_open_elements() {
    assert_eq!(shape_of("<div><b><i>x</div>y", "div"), "div(b(i(#text)))");
    let document = parse("<div><b><i>x</div>y");
    assert!(
        document
            .get_nodes()
            .iter()
            .any(|n| matches!(n.get_kind(), NodeKind::Text(t) if t == "y"))
    );
}

#[test]
fn parsing_never_panics_on_pathological_input() {
    for source in [
        "<",
        "<<<<",
        "<a",
        "<a b",
        "<a b=",
        "<a b='",
        "</",
        "<!",
        "<!-",
        "<!--",
        "<!---->",
        "<table><tr><tr><td><th><caption><col><td>",
        "<p><p><p><li><li><dd><dt>",
        "<script",
        "<script>",
        "<textarea>&",
        "<title>&amp",
        "\u{1F600}<\u{1F600}>",
        "<a title='\u{e9}>'>\u{e9}</a>",
    ] {
        let _ = parse(source);
    }
}
