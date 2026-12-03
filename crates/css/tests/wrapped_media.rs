use css::{StyleContext, parse_stylesheet, style_document_with_context};
use html::parse_raw_html;

fn color(sheet: &css::Stylesheet, context: StyleContext) -> Option<String> {
    let document = parse_raw_html("<p id=t>x</p>".into());
    let styles = style_document_with_context(&document, std::slice::from_ref(sheet), context);
    let node = document.get_element_by_id("t").expect("element");
    styles.value_for(node, "color").map(str::to_owned)
}

#[test]
fn a_print_only_wrapped_stylesheet_does_not_apply_on_screen() {
    // The shape the loader gives a sheet whose element has `media=print`.
    let wrapped = parse_stylesheet(
        "@media print {\n@charset \"utf-8\"; @font-face { font-family: F; src: url(f.woff2) }\n\
         @keyframes k { from { opacity: 0 } to { opacity: 1 } }\np { color: red }\n}",
    );
    assert_eq!(
        color(&wrapped, StyleContext::default()).as_deref(),
        Some("black")
    );
    let print = StyleContext {
        screen: false,
        ..StyleContext::default()
    };
    assert_eq!(color(&wrapped, print).as_deref(), Some("red"));
}

#[test]
fn a_dark_scheme_wrapped_stylesheet_follows_the_context() {
    let wrapped = parse_stylesheet("@media (prefers-color-scheme: dark) {\np { color: white }\n}");
    assert_eq!(
        color(&wrapped, StyleContext::default()).as_deref(),
        Some("black")
    );
    let dark = StyleContext {
        prefers_dark: true,
        ..StyleContext::default()
    };
    assert_eq!(color(&wrapped, dark).as_deref(), Some("white"));
}

#[test]
fn keyframes_inside_a_wrapped_stylesheet_still_animate() {
    let wrapped = parse_stylesheet(
        "@media screen {\n@keyframes fade { from { opacity: 0 } to { opacity: 1 } }\n\
         p { animation: fade 1s linear }\n}",
    );
    let document = parse_raw_html("<p id=t>x</p>".into());
    let styles =
        css::style_document_at(&document, &[wrapped], std::time::Duration::from_millis(500));
    let node = document.get_element_by_id("t").expect("element");
    assert_eq!(styles.value_for(node, "opacity"), Some("0.5"));
}
