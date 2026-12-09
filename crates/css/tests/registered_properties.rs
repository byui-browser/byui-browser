//! `@property` registered custom properties through the public cascade.

use css::{ComputedStyles, parse_stylesheet, style_document};
use html::parse_raw_html;

fn value(
    styles: &ComputedStyles,
    document: &html::HTMLDocument,
    id: &str,
    property: &str,
) -> Option<String> {
    let node = document.get_element_by_id(id)?;
    styles.value_for(node, property).map(str::to_owned)
}

#[test]
fn registered_properties_use_initial_value_and_inherits_flag() {
    let document = parse_raw_html("<div id='outer'><p id='inner'>x</p></div>");
    let sheet = parse_stylesheet(
        "@property --len { syntax: '<length>'; inherits: false; initial-value: 50px }
         @property --col { syntax: '<color>'; inherits: true; initial-value: red }
         @property --typed { syntax: '<length>'; inherits: true; initial-value: 7px }
         #outer { --len: 10px; --typed: notalength; }
         #inner { width: var(--len); background-color: var(--col); height: var(--typed); }",
    );
    let styles = style_document(&document, &[sheet]);
    // `inherits: false` stops --len reaching #inner, so the initial value wins.
    assert_eq!(
        value(&styles, &document, "inner", "width").as_deref(),
        Some("50px")
    );
    assert_eq!(
        value(&styles, &document, "outer", "--len").as_deref(),
        Some("10px")
    );
    // An unset inheriting property resolves to its initial value.
    assert_eq!(
        value(&styles, &document, "inner", "background-color").as_deref(),
        Some("red")
    );
    // A value violating the registered syntax falls back to the initial value.
    assert_eq!(
        value(&styles, &document, "inner", "height").as_deref(),
        Some("7px")
    );
}

#[test]
fn unregistered_custom_properties_still_inherit() {
    let document = parse_raw_html("<div id='outer'><p id='inner'>x</p></div>");
    let sheet = parse_stylesheet("#outer { --x: 10px } #inner { width: var(--x) }");
    let styles = style_document(&document, &[sheet]);
    assert_eq!(
        value(&styles, &document, "inner", "width").as_deref(),
        Some("10px")
    );
}
