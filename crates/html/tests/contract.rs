use html::{
    Attribute, Doctype, ElementData, HTMLDocument, Namespace, NodeID, NodeKind, Query,
    parse_raw_html,
};

const SIMPLE_HTML: &str = include_str!("../../../tests/html/simple.html");
const VALID_HTML: &str = include_str!("../../../tests/html/valid.html");

#[test]
fn arena_document_starts_with_a_document_root() {
    let document = HTMLDocument::new();
    assert_eq!(document.get_root().get(), 0);
    assert!(matches!(
        document.get_nodes()[document.get_root().get()].get_kind(),
        NodeKind::Document
    ));
}

#[test]
fn inner_html_serializes_markup_and_escapes_text_and_attributes() {
    let mut document = HTMLDocument::new();
    let paragraph = document.push_node(NodeKind::Element(html::ElementData::new(
        "p".into(),
        Namespace::Html,
        vec![Attribute::new("title".into(), "A & \"B\"".into())],
    )));
    let text = document.push_node(NodeKind::Text("<hello & goodbye>".into()));
    document.append_child(*document.get_root(), paragraph);
    document.append_child(paragraph, text);

    assert_eq!(
        document.inner_html(),
        "<p title=\"A &amp; &quot;B&quot;\">&lt;hello &amp; goodbye></p>"
    );
}

#[test]
fn create_element_follows_html_document_rules() {
    let mut document = HTMLDocument::new();

    let element = document.create_element("DiV-Card").expect("valid name");
    let node = document.get_node(element).expect("created node");

    assert_eq!(node.get_parent(), None);
    assert_eq!(node.get_children(), &Vec::new());
    assert!(matches!(
        node.get_kind(),
        NodeKind::Element(element)
            if element.get_name() == "div-card"
                && *element.get_namespace() == Namespace::Html
                && element.get_attributes().is_empty()
    ));
}

#[test]
fn create_element_rejects_invalid_names() {
    let mut document = HTMLDocument::new();

    for name in ["", "1div", "div name", "div/name", "div>"] {
        assert_eq!(
            document.create_element(name),
            Err(html::DomError::InvalidCharacter),
            "expected {name:?} to be rejected"
        );
    }
}

#[test]
fn arena_nodes_are_connected_with_stable_ids() {
    let mut document = HTMLDocument::new();
    let paragraph = document.push_node(NodeKind::Element(ElementData::new(
        "p".into(),
        Namespace::Html,
        vec![Attribute::new("class".into(), "intro".into())],
    )));
    let text = document.push_node(NodeKind::Text("Hello".into()));
    document.append_child(*document.get_root(), paragraph);
    document.append_child(paragraph, text);
    assert_eq!(
        document.get_nodes()[paragraph.get()].get_parent(),
        Some(*document.get_root())
    );
    assert_eq!(
        document.get_nodes()[paragraph.get()].get_children(),
        &vec![text]
    );
}

#[test]
fn parses_simple_fixture_into_typed_nodes_and_queries() {
    let document = parse_raw_html(SIMPLE_HTML.to_owned());
    assert_eq!(document.query("html").len(), 1);
    assert_eq!(document.query("meta").len(), 2);
    let viewport = document
        .query("meta")
        .into_iter()
        .find(|node| {
            matches!(
                node.get_kind(),
                NodeKind::Element(element)
                    if element.get_attributes().iter().any(|attribute| {
                        attribute.get_name() == "name" && attribute.get_value() == "viewport"
                    })
            )
        })
        .expect("viewport");
    assert!(matches!(
        viewport.get_kind(),
        NodeKind::Element(element)
            if element.get_attributes().iter().any(|attribute| {
                attribute.get_name() == "content"
                    && attribute.get_value() == "width=device-width, initial-scale=1.0"
            })
    ));
    assert!(document.get_nodes().iter().any(
        |node| matches!(node.get_kind(), NodeKind::Doctype(doctype) if doctype.get_name().as_deref() == Some("html"))
    ));
}

#[test]
fn tokenizes_tags_text_doctypes_and_comments() {
    let document = parse_raw_html("<!doctype html><!-- note --><p>hi</p>".to_owned());
    assert!(document.get_nodes().iter().any(
        |node| matches!(node.get_kind(), NodeKind::Doctype(doctype) if doctype.get_name().as_deref() == Some("html"))
    ));
    assert!(
        document.get_nodes().iter().any(
            |node| matches!(node.get_kind(), NodeKind::Comment(comment) if comment == " note ")
        )
    );
    assert!(
        document
            .get_nodes()
            .iter()
            .any(|node| matches!(node.get_kind(), NodeKind::Text(text) if text == "hi"))
    );
    assert_eq!(document.query("p").len(), 1);
}

#[test]
fn builds_legacy_tree_without_pushing_void_elements() {
    let document = parse_raw_html("<p>before<br>after</p><p>next</p>".to_owned());
    let paragraphs = document
        .get_nodes()
        .iter()
        .filter(
            |node| matches!(node.get_kind(), NodeKind::Element(element) if element.get_name() == "p"),
        )
        .collect::<Vec<_>>();
    assert_eq!(paragraphs.len(), 2);
    assert_eq!(paragraphs[1].get_parent(), Some(*document.get_root()));
    assert_eq!(
        document
            .get_nodes()
            .iter()
            .filter(|node| matches!(node.get_kind(), NodeKind::Text(_)))
            .count(),
        3
    );
}

/// The id of the first `name` element in `document`'s arena.
fn first_element(document: &HTMLDocument, name: &str) -> Option<NodeID> {
    document
        .get_nodes()
        .iter()
        .position(|node| {
            matches!(node.get_kind(), NodeKind::Element(element) if element.get_name() == name)
        })
        .map(NodeID::new)
}

/// The text content of the first `name` element in `document`.
fn first_text(document: &HTMLDocument, name: &str) -> Option<String> {
    document.text_content(first_element(document, name)?)
}

#[test]
fn script_and_style_contents_are_raw_text() {
    let source = "<script>for(;b<d;){x=a&amp;&&b>c}</script>\
                  <style>a>b{content:\"</p>\"}</style>\
                  <p>after</p>";
    let document = parse_raw_html(source.to_owned());
    assert_eq!(
        first_text(&document, "script").as_deref(),
        Some("for(;b<d;){x=a&amp;&&b>c}")
    );
    assert_eq!(
        first_text(&document, "style").as_deref(),
        Some("a>b{content:\"</p>\"}")
    );
    // Nothing inside the script became an element, and the paragraph after
    // it is a sibling rather than a child of the script.
    assert!(document.query("d").is_empty());
    let paragraph = first_element(&document, "p").unwrap();
    let script = first_element(&document, "script").unwrap();
    assert_eq!(
        document.get_node(paragraph).unwrap().get_parent(),
        document.get_node(script).unwrap().get_parent()
    );
}

#[test]
fn raw_text_end_tags_match_case_insensitively_and_need_a_delimiter() {
    let document = parse_raw_html("<SCRIPT>a='</scripts>'</ScRiPt ><b>x</b>".to_owned());
    assert_eq!(
        first_text(&document, "script").as_deref(),
        Some("a='</scripts>'")
    );
    assert_eq!(first_text(&document, "b").as_deref(), Some("x"));
    // Without an end tag the text runs to the end of the input.
    let unterminated = parse_raw_html("<script>if (a<b) {".to_owned());
    assert_eq!(
        first_text(&unterminated, "script").as_deref(),
        Some("if (a<b) {")
    );
}

#[test]
fn title_and_textarea_decode_character_references_but_hold_no_markup() {
    let document =
        parse_raw_html("<title>A &amp; <b>B</b></title><textarea>1 &lt; 2</textarea>".to_owned());
    assert_eq!(
        first_text(&document, "title").as_deref(),
        Some("A & <b>B</b>")
    );
    assert_eq!(first_text(&document, "textarea").as_deref(), Some("1 < 2"));
    assert!(document.query("b").is_empty());
}

#[test]
fn comments_end_at_the_first_double_dash_close() {
    let document = parse_raw_html("<!-- a > b --><p>c</p>".to_owned());
    assert!(
        document
            .get_nodes()
            .iter()
            .any(|node| matches!(node.get_kind(), NodeKind::Comment(text) if text == " a > b "))
    );
    assert_eq!(first_text(&document, "p").as_deref(), Some("c"));
}

#[test]
fn quoted_attribute_values_may_contain_greater_than_signs() {
    let document = parse_raw_html("<a title=\"x > y\" href='/?a>b'>link</a>".to_owned());
    let link = first_element(&document, "a").unwrap();
    let NodeKind::Element(element) = document.get_node(link).unwrap().get_kind() else {
        panic!("link is an element");
    };
    let value = |name: &str| {
        element
            .get_attributes()
            .iter()
            .find(|attribute| attribute.get_name() == name)
            .map(|attribute| attribute.get_value().clone())
    };
    assert_eq!(value("title").as_deref(), Some("x > y"));
    assert_eq!(value("href").as_deref(), Some("/?a>b"));
    assert_eq!(first_text(&document, "a").as_deref(), Some("link"));
}

#[test]
fn less_than_signs_that_cannot_start_a_tag_are_text() {
    let document = parse_raw_html("<p>a<3 and b < c</p>".to_owned());
    assert_eq!(first_text(&document, "p").as_deref(), Some("a<3 and b < c"));
    let paragraph = first_element(&document, "p").unwrap();
    assert_eq!(
        document.get_node(paragraph).unwrap().get_children().len(),
        1,
        "the literal `<` joins the surrounding text node"
    );
}

#[test]
fn malformed_legacy_input_does_not_panic() {
    assert!(
        !parse_raw_html("<div><p>unclosed".to_owned())
            .get_nodes()
            .is_empty()
    );
}
#[test]
fn valid_fixture_has_expected_arena_shape_and_text() {
    assert_eq!(VALID_HTML.lines().count(), 100);
    let document = parse_raw_html(VALID_HTML.to_owned());
    let body_id = document.get_element_by_id("page").expect("body id");
    let html_id = document.get_nodes()[body_id.get()]
        .get_parent()
        .expect("html parent");
    assert!(
        document
            .text_content(body_id)
            .expect("body text")
            .contains("Building a Small HTML Tree")
    );
    assert!(document.get_nodes().iter().any(
        |node| matches!(node.get_kind(), NodeKind::Element(element) if element.get_name() == "footer")
    ));
    assert!(
        matches!(document.get_nodes()[html_id.get()].get_kind(), NodeKind::Element(element) if element.get_name() == "html")
    );
}

#[test]
fn get_element_by_id_returns_the_first_matching_descendant_in_tree_order() {
    let document = parse_raw_html(
        "<div id='duplicate'><span id='target'></span></div><p id='target'></p>".to_owned(),
    );

    let first_target = document
        .get_element_by_id("target")
        .expect("target element");
    assert_eq!(
        document.get_nodes()[first_target.get()].get_parent(),
        Some(html::NodeID::new(1))
    );
}

#[test]
fn get_element_by_id_matches_exactly_and_ignores_detached_nodes() {
    let mut document = parse_raw_html("<div id='target'></div>".to_owned());
    let detached = document.push_node(NodeKind::Element(ElementData::new(
        "span".into(),
        Namespace::Html,
        vec![Attribute::new("id".into(), "detached".into())],
    )));

    assert_eq!(document.get_element_by_id("TARGET"), None);
    assert_eq!(document.get_element_by_id("detached"), None);
    assert_eq!(
        document.get_element_by_id("target"),
        Some(html::NodeID::new(1))
    );
    assert_eq!(document.get_node(detached).unwrap().get_parent(), None);
}

#[test]
fn get_element_by_id_accepts_an_empty_id() {
    let document = parse_raw_html("<div id=''></div>".to_owned());

    assert_eq!(document.get_element_by_id(""), Some(html::NodeID::new(1)));
}

#[test]
fn class_list_exposes_the_class_attribute_as_an_ordered_set() {
    let mut document = parse_raw_html("<div class='  card card featured\t'></div>".to_owned());
    let element = html::NodeID::new(1);
    let mut class_list = document.class_list(element).expect("element class list");

    assert_eq!(class_list.length(), 2);
    assert_eq!(class_list.item(0), Some("card".to_owned()));
    assert_eq!(class_list.item(2), None);
    assert!(class_list.contains("featured"));
    assert_eq!(class_list.value(), "  card card featured\t");

    class_list.add(&["selected", "card"]).unwrap();
    assert_eq!(class_list.value(), "card featured selected");
    class_list.remove(&["featured"]).unwrap();
    assert_eq!(class_list.value(), "card selected");
}

#[test]
fn class_list_mutations_update_the_element_attribute() {
    let mut document = parse_raw_html("<div class='card'></div>".to_owned());
    let element = html::NodeID::new(1);

    {
        let mut class_list = document.class_list(element).unwrap();
        assert_eq!(class_list.toggle("active", None), Ok(true));
        assert_eq!(class_list.toggle("active", Some(false)), Ok(false));
        assert_eq!(class_list.replace("card", "panel"), Ok(true));
        class_list.set_value("panel  wide wide");
    }

    let NodeKind::Element(element) = document.get_node(html::NodeID::new(1)).unwrap().get_kind()
    else {
        panic!("expected element");
    };
    assert_eq!(
        element
            .get_attributes()
            .iter()
            .find(|attribute| attribute.get_name() == "class")
            .map(|attribute| attribute.get_value().as_str()),
        Some("panel  wide wide")
    );
}

#[test]
fn class_list_validates_all_tokens_before_mutating() {
    let mut document = parse_raw_html("<div class='card'></div>".to_owned());
    let mut class_list = document.class_list(html::NodeID::new(1)).unwrap();

    assert_eq!(
        class_list.add(&["valid", "has space"]),
        Err(html::DomError::InvalidClass)
    );
    assert_eq!(class_list.value(), "card");
    assert_eq!(class_list.remove(&[""]), Err(html::DomError::Syntax));
}

#[test]
fn remove_detaches_a_node_but_preserves_its_subtree() {
    let mut document =
        parse_raw_html("<section><span id='target'>text</span></section><p></p>".to_owned());
    let section = html::NodeID::new(1);
    let span = document.get_element_by_id("target").expect("target");
    let text = document
        .get_nodes()
        .iter()
        .position(|node| matches!(node.get_kind(), NodeKind::Text(value) if value == "text"))
        .map(html::NodeID::new)
        .expect("text node");

    document.remove(section);

    assert_eq!(document.get_node(section).unwrap().get_parent(), None);
    assert_eq!(document.get_node(span).unwrap().get_parent(), Some(section));
    assert_eq!(document.get_node(text).unwrap().get_parent(), Some(span));
    assert_eq!(document.get_element_by_id("target"), None);
}

#[test]
fn remove_of_detached_or_root_nodes_is_a_no_op() {
    let mut document = parse_raw_html("<div></div>".to_owned());
    let detached = document.push_node(NodeKind::Comment("detached".into()));
    let children_before = document.get_nodes()[document.get_root().get()]
        .get_children()
        .clone();

    document.remove(detached);
    document.remove(*document.get_root());

    assert_eq!(document.get_node(detached).unwrap().get_parent(), None);
    assert_eq!(
        document.get_nodes()[document.get_root().get()].get_children(),
        &children_before
    );
}

#[test]
fn parses_attributes_and_boolean_attributes_as_ordered_values() {
    let document = parse_raw_html("<input disabled class='field' data-count=3>".to_owned());
    let input = document.query("input").pop().expect("input");
    let NodeKind::Element(element) = input.get_kind() else {
        panic!("expected an input element");
    };
    assert_eq!(
        element
            .get_attributes()
            .iter()
            .find(|attribute| attribute.get_name() == "disabled")
            .map(|attribute| attribute.get_value()),
        Some(&String::new())
    );
    assert_eq!(
        element
            .get_attributes()
            .iter()
            .find(|attribute| attribute.get_name() == "class")
            .map(|attribute| attribute.get_value()),
        Some(&"field".to_owned())
    );
    assert_eq!(
        element
            .get_attributes()
            .iter()
            .find(|attribute| attribute.get_name() == "data-count")
            .map(|attribute| attribute.get_value()),
        Some(&"3".to_owned())
    );
}

#[test]
fn parse_5_nested_children_finds_the_text_node() {
    let document =
        parse_raw_html("<div><div><div><div><div>Hello</div></div></div></div></div>".to_owned());

    let text_nodes = document
        .get_nodes()
        .iter()
        .enumerate()
        .filter_map(|(index, node)| match node.get_kind() {
            NodeKind::Text(text) => Some((html::NodeID::new(index), text.as_str())),
            _ => None,
        })
        .collect::<Vec<_>>();

    assert_eq!(text_nodes, vec![(html::NodeID::new(6), "Hello")]);
    assert_eq!(document.text_content(text_nodes[0].0), Some("Hello".into()));

    let mut current = text_nodes[0].0;
    for _ in 0..5 {
        current = document.get_nodes()[current.get()]
            .get_parent()
            .expect("nested parent");
        assert!(matches!(
            document.get_nodes()[current.get()].get_kind(),
            NodeKind::Element(_)
        ));
    }
    assert_eq!(
        document.get_nodes()[current.get()].get_parent(),
        Some(*document.get_root())
    );
}

#[test]
fn handles_empty_input_and_text_without_markup() {
    let empty = parse_raw_html(String::new());
    assert_eq!(empty.get_nodes().len(), 1);
    assert!(matches!(
        empty.get_nodes()[empty.get_root().get()].get_kind(),
        NodeKind::Document
    ));

    let text = parse_raw_html("plain text < and > signs".to_owned());
    assert_eq!(text.text_content(*text.get_root()), None);
}

#[test]
fn text_content_matches_dom_node_type_rules() {
    let mut document = HTMLDocument::new();
    let element = document.push_node(NodeKind::Element(ElementData::new(
        "section".into(),
        Namespace::Html,
        Vec::new(),
    )));
    let first_text = document.push_node(NodeKind::Text("before".into()));
    let comment = document.push_node(NodeKind::Comment("ignored by elements".into()));
    let second_text = document.push_node(NodeKind::Text("after".into()));
    let doctype = document.push_node(NodeKind::Doctype(Doctype::new(
        Some("html".into()),
        None,
        None,
    )));
    document.append_child(*document.get_root(), element);
    document.append_child(element, first_text);
    document.append_child(element, comment);
    document.append_child(element, second_text);

    assert_eq!(document.text_content(element), Some("beforeafter".into()));
    assert_eq!(document.text_content(first_text), Some("before".into()));
    assert_eq!(
        document.text_content(comment),
        Some("ignored by elements".into())
    );
    assert_eq!(document.text_content(*document.get_root()), None);
    assert_eq!(document.text_content(doctype), None);
    assert_eq!(document.text_content(html::NodeID::new(999)), None);
}

#[test]
fn handles_unclosed_tags_and_mismatched_closing_tags() {
    let document = parse_raw_html("<div><p>first</div><p>second".to_owned());
    let paragraphs = document.query("p");
    assert_eq!(paragraphs.len(), 2);
    let first_id = document
        .get_nodes()
        .iter()
        .position(|node| node == &paragraphs[0])
        .map(html::NodeID::new)
        .expect("first paragraph id");
    let second_id = document
        .get_nodes()
        .iter()
        .position(|node| node == &paragraphs[1])
        .map(html::NodeID::new)
        .expect("second paragraph id");
    assert_eq!(document.text_content(first_id), Some("first".into()));
    assert_eq!(document.text_content(second_id), Some("second".into()));
}

#[test]
fn preserves_void_element_siblings_and_does_not_push_void_nodes() {
    let document = parse_raw_html("<p>before<br>after<img src=x>tail</p>".to_owned());
    let paragraph = document.query("p").pop().expect("paragraph");
    let paragraph_id = document
        .get_nodes()
        .iter()
        .position(|node| node == &paragraph)
        .map(html::NodeID::new)
        .expect("paragraph id");
    assert_eq!(
        document.text_content(paragraph_id),
        Some("beforeaftertail".into())
    );
    for tag in ["br", "img"] {
        let node_id = paragraph
            .get_children()
            .iter()
            .copied()
            .find(|id| {
                matches!(
                    document.get_nodes()[id.get()].get_kind(),
                    NodeKind::Element(element) if element.get_name() == tag
                )
            })
            .expect("void element child");
        assert!(
            document.get_nodes()[node_id.get()]
                .get_children()
                .is_empty()
        );
    }
}

#[test]
fn keeps_incomplete_tag_text_and_unterminated_attribute_values() {
    let incomplete = parse_raw_html("hello <p".to_owned());
    assert_eq!(incomplete.text_content(*incomplete.get_root()), None);

    let attributes = parse_raw_html("<input value='unfinished>".to_owned());
    let input = attributes.query("input").pop().expect("input");
    assert!(matches!(
        input.get_kind(),
        NodeKind::Element(element)
            if element.get_attributes().iter().any(|attribute| {
                attribute.get_name() == "value" && attribute.get_value() == "unfinished"
            })
    ));
}

#[test]
fn extracts_inline_script_sources_in_document_order() {
    let document = parse_raw_html(
        "<script>print()</script><div><script>fetch('https://example.com')</script></div>"
            .to_owned(),
    );

    assert_eq!(
        document.script_sources(),
        ["print()", "fetch('https://example.com')"]
    );
}

#[test]
fn outer_html_serializes_one_subtree_including_the_node() {
    let document = parse_raw_html(
        "<p>before</p><svg id=s viewBox='0 0 1 1'><path d='M0 0'/><text>a &amp; b</text></svg>"
            .to_owned(),
    );
    let svg = document.get_element_by_id("s").expect("svg element");
    assert_eq!(
        document.outer_html(svg).as_deref(),
        Some(
            "<svg id=\"s\" viewbox=\"0 0 1 1\"><path d=\"M0 0\"></path><text>a &amp; b</text></svg>"
        )
    );
    assert_eq!(document.outer_html(html::NodeID::new(10_000)), None);
}

/// The tree under `id` as nested tag names, with text as `"#text"`, for
/// comparing tree shapes.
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
        _ => "#other".to_owned(),
    }
}

#[test]
fn table_rows_and_cells_get_implied_row_groups_and_rows() {
    let document = parse_raw_html("<table><tr><td>a<td>b<tr><th>c</table>".to_owned());
    let table = first_element(&document, "table").unwrap();
    assert_eq!(
        shape(&document, table),
        "table(tbody(tr(td(#text) td(#text)) tr(th(#text))))"
    );
    // A cell directly in a table gets both a row group and a row.
    let document = parse_raw_html("<table><td>x</td></table>".to_owned());
    let table = first_element(&document, "table").unwrap();
    assert_eq!(shape(&document, table), "table(tbody(tr(td(#text))))");
}

#[test]
fn row_groups_close_the_previous_group_but_nested_tables_stay_separate() {
    let document = parse_raw_html(
        "<table><thead><tr><td>h<tbody><tr><td><table><tr><td>in</table>out</table>".to_owned(),
    );
    let table = first_element(&document, "table").unwrap();
    assert_eq!(
        shape(&document, table),
        "table(thead(tr(td(#text))) tbody(tr(td(table(tbody(tr(td(#text)))) #text))))"
    );
}

#[test]
fn block_starts_close_an_open_paragraph_and_list_items_close_siblings() {
    let document = parse_raw_html("<p>one<div>two</div><p>three<p>four".to_owned());
    let root = *document.get_root();
    let paragraphs: Vec<_> = document
        .get_nodes()
        .iter()
        .filter(|node| matches!(node.get_kind(), NodeKind::Element(e) if e.get_name() == "p"))
        .collect();
    assert_eq!(paragraphs.len(), 3);
    assert!(paragraphs.iter().all(|p| p.get_parent() == Some(root)));

    let document = parse_raw_html("<ul><li>a<li>b<ul><li>c</ul><li>d</ul>".to_owned());
    let list = first_element(&document, "ul").unwrap();
    assert_eq!(
        shape(&document, list),
        "ul(li(#text) li(#text ul(li(#text))) li(#text))"
    );
    let document = parse_raw_html("<dl><dt>t<dd>d<dt>u</dl>".to_owned());
    let list = first_element(&document, "dl").unwrap();
    assert_eq!(shape(&document, list), "dl(dt(#text) dd(#text) dt(#text))");
    let document = parse_raw_html("<select><option>a<option>b</select>".to_owned());
    let select = first_element(&document, "select").unwrap();
    assert_eq!(
        shape(&document, select),
        "select(option(#text) option(#text))"
    );
}

#[test]
fn a_paragraph_inside_a_button_or_cell_is_not_closed_from_outside_it() {
    let document = parse_raw_html("<p><button><div>x</div></button></p>".to_owned());
    let paragraph = first_element(&document, "p").unwrap();
    assert_eq!(shape(&document, paragraph), "p(button(div(#text)))");
}
