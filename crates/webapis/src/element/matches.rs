//! `Element.matches()` on script element wrappers.
//!
//! The selector support is shared with `querySelector()` and `closest()`: type
//! selectors, `*`, IDs, classes, compounds of those, and comma-separated
//! selector lists are supported. Unsupported selector syntax is reported as a
//! `SyntaxError`, as required by the DOM API.

use std::sync::{Arc, Mutex};

use html::NodeID;
use js::{Object, Value};

use crate::document::Document;
use crate::element::Element;

/// Installs `Element.matches(selectors)` on the wrapper `object`.
///
/// The selector argument is converted with JavaScript `ToString`. The method
/// tests the element itself, including detached elements, and returns `false`
/// when the backing node is no longer an element. Invalid selectors produce a
/// `SyntaxError`.
pub(super) fn install(object: &Object, element: &Element, document: &Arc<Mutex<Document>>) {
    let node = element.node;
    let document = Arc::clone(document);
    object.set_method(
        "matches",
        Arc::new(move |arguments| {
            let selector = arguments.first().unwrap_or(&Value::Undefined).to_string();
            let matches = matches_node(&document.lock().unwrap(), node, &selector)
                .map_err(|error| js::JsError::new(format!("SyntaxError: {error}")))?;
            Ok(Value::Boolean(matches))
        }),
    );
}

/// Returns whether `node` is an element matching the selector list.
fn matches_node(
    document: &Document,
    node: NodeID,
    selector: &str,
) -> Result<bool, crate::selector::SelectorError> {
    let Some(source) = document.html_document() else {
        crate::selector::parse_selector_list(selector)?;
        return Ok(false);
    };
    let compiled =
        crate::selector::CompiledSelector::new(source, selector, document.focused_element())?;
    Ok(compiled.matches(node))
}

#[cfg(test)]
mod tests {
    use html::parse_raw_html;
    use js::{Realm, Value};

    use crate::document::{Document, register_document};

    fn realm_with(markup: &str) -> Realm {
        let mut realm = Realm::new();
        register_document(
            &mut realm,
            Document::from_html_document(&parse_raw_html(markup)),
        )
        .unwrap();
        realm
    }

    fn eval(realm: &mut Realm, script: &str) -> Value {
        realm
            .evaluate_script(script)
            .unwrap_or_else(|error| panic!("{script}: {error:?}"))
    }

    #[test]
    fn matches_tests_the_element_itself() {
        let mut realm =
            realm_with("<main id='app' class='panel ready'><span id='child'></span></main>");
        assert_eq!(
            eval(
                &mut realm,
                "var app = document.getElementById('app'); app.matches('main.panel.ready')",
            ),
            Value::Boolean(true)
        );
        assert_eq!(
            eval(&mut realm, "document.getElementById('app').matches('span')"),
            Value::Boolean(false)
        );
    }

    #[test]
    fn matches_supports_wildcards_and_selector_lists() {
        let mut realm = realm_with("<main id='app' class='panel'></main>");
        assert_eq!(
            eval(&mut realm, "document.getElementById('app').matches('*')"),
            Value::Boolean(true)
        );
        assert_eq!(
            eval(
                &mut realm,
                "document.getElementById('app').matches('article, #app, .missing')",
            ),
            Value::Boolean(true)
        );
    }

    #[test]
    fn matches_observes_attribute_changes_and_converts_arguments() {
        let mut realm = realm_with("<main id='app'></main>");
        assert_eq!(
            eval(
                &mut realm,
                "var app = document.getElementById('app'); app.setAttribute('class', 'ready'); app.matches('.ready')",
            ),
            Value::Boolean(true)
        );
        assert_eq!(
            eval(
                &mut realm,
                "var app = document.getElementById('app'); app.matches(null) + ':' + app.matches() + ':' + app.matches('main#app')",
            ),
            Value::String("false:false:true".to_owned())
        );
    }

    #[test]
    fn matches_throws_syntax_error_for_invalid_selectors() {
        let realm = realm_with("<main id='app'></main>");
        let error = realm
            .evaluate_script("document.getElementById('app').matches('##')")
            .unwrap_err();
        assert!(error.to_string().contains("SyntaxError"), "{error}");
    }
}
