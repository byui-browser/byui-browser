//! `ParentNode.prepend()` on script element wrappers.
//!
//! Strings become text nodes and existing element wrappers are moved. The
//! arguments are inserted before the element's first child in argument order.

use std::sync::{Arc, Mutex};

use js::{Object, Value};

use crate::document::Document;
use crate::element::Element;

use super::{mutate_tree, node_inputs};

/// Installs `ParentNode.prepend(...nodes)` on the wrapper `object` for `element`.
pub(super) fn install(object: &Object, element: &Element, document: &Arc<Mutex<Document>>) {
    let node = element.node;
    let document = Arc::clone(document);
    object.set_method(
        "prepend",
        Arc::new(move |arguments| {
            let (inputs, inserted) = node_inputs(arguments);
            log::debug!("Element.prepend() with {} arguments", arguments.len());
            mutate_tree(&document, &inserted, &[], |document| {
                document.prepend(node, &inputs)
            })?;
            Ok(Value::Undefined)
        }),
    );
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
            Document::from_html_document(&parse_raw_html(markup.to_owned())),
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
    fn prepend_inserts_strings_and_moves_elements_before_existing_children() {
        let mut realm = realm_with("<div id='p'><a id='one'></a></div><b id='two'></b>");
        assert_eq!(
            eval(
                &mut realm,
                "var parent = document.getElementById('p'); \
                 parent.prepend('x<', document.getElementById('two'), 7); parent.outerHTML"
            ),
            Value::String("<div id=\"p\">x&lt;<b id=\"two\"></b>7<a id=\"one\"></a></div>".into())
        );
    }

    #[test]
    fn prepend_with_no_arguments_leaves_the_element_unchanged() {
        let mut realm = realm_with("<div id='p'><a id='one'></a></div>");
        assert_eq!(
            eval(
                &mut realm,
                "var parent = document.getElementById('p'); parent.prepend(); parent.outerHTML"
            ),
            Value::String("<div id=\"p\"><a id=\"one\"></a></div>".into())
        );
    }
}
