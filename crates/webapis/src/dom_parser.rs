//! The `DOMParser` interface.
//!
//! `new DOMParser().parseFromString(markup, type)` parses `markup` with the
//! workspace HTML parser and returns a new, script-inert `Document` that
//! shares this realm's DOM interfaces (so `querySelector`, `body`,
//! `documentElement`, `instanceof HTMLElement`, and so on work). Scripts in
//! the markup are never executed. Markup without an `<html` tag gets the
//! implied `html`/`head`/`body` structure added by a small wrapper (the
//! workspace parser is not a full HTML5 tree builder, so other implied-tag
//! rules are not applied). An unsupported `type` throws `TypeError`.
//!
//! Limitations: this engine has no XML parser. `text/xml`,
//! `application/xml`, `application/xhtml+xml`, and `image/svg+xml` are parsed
//! with the HTML parser, so XML-specific behavior (case-sensitive names,
//! namespaces, CDATA, strict well-formedness) is not provided. The one
//! malformed-input check is that input that does not start with `<` yields a
//! document whose root is a `parsererror` element, as browsers do. The
//! `contentType` of the returned document is not updated.

use std::sync::{Arc, Mutex};

use js::{JsError, JsResult, Object, Realm, Value};

use crate::Document;
use crate::interfaces;

const HTML_TYPE: &str = "text/html";
const XML_TYPES: [&str; 4] = [
    "text/xml",
    "application/xml",
    "application/xhtml+xml",
    "image/svg+xml",
];

/// The workspace parser does not synthesize `html`, `head`, and `body`, so
/// markup without an `<html` tag is wrapped here: a leading doctype is kept,
/// a leading run of `title`/`meta`/`link`/`base`/`style` elements goes in the
/// head, and the rest goes in the body.
fn with_implied_structure(markup: &str) -> String {
    let lower = markup.to_ascii_lowercase();
    if lower.contains("<html") {
        return markup.to_owned();
    }
    let mut rest = markup.trim_start();
    let mut doctype = "";
    if lower.trim_start().starts_with("<!doctype")
        && let Some(end) = rest.find('>')
    {
        doctype = &rest[..=end];
        rest = rest[end + 1..].trim_start();
    }
    let mut head = String::new();
    loop {
        let lower_rest = rest.to_ascii_lowercase();
        let end = if lower_rest.starts_with("<title") {
            lower_rest.find("</title>").map(|at| at + "</title>".len())
        } else if lower_rest.starts_with("<style") {
            lower_rest.find("</style>").map(|at| at + "</style>".len())
        } else if lower_rest.starts_with("<meta")
            || lower_rest.starts_with("<link")
            || lower_rest.starts_with("<base")
        {
            lower_rest.find('>').map(|at| at + 1)
        } else {
            None
        };
        match end {
            Some(end) => {
                head.push_str(&rest[..end]);
                rest = rest[end..].trim_start();
            }
            None => break,
        }
    }
    if lower.contains("<body") {
        format!("{doctype}<html><head>{head}</head>{rest}</html>")
    } else {
        format!("{doctype}<html><head>{head}</head><body>{rest}</body></html>")
    }
}

fn parse_from_string(document: &Arc<Mutex<Document>>, arguments: &[Value]) -> JsResult<Value> {
    let markup = arguments.first().map(Value::to_string).unwrap_or_default();
    let mime = arguments
        .get(1)
        .map(|value| value.to_string().trim().to_ascii_lowercase())
        .unwrap_or_default();
    let source = if mime == HTML_TYPE {
        html::parse_raw_html(with_implied_structure(&markup))
    } else if XML_TYPES.contains(&mime.as_str()) {
        if markup.trim_start().starts_with('<') {
            html::parse_raw_html(&markup)
        } else {
            html::parse_raw_html(
                "<parsererror>This page contains the following errors: Start tag expected, '&lt;' not found</parsererror>",
            )
        }
    } else {
        return Err(JsError::thrown(interfaces::type_error(&format!(
            "Failed to execute 'parseFromString' on 'DOMParser': The provided value '{mime}' is not a valid enum value of type SupportedType."
        ))));
    };
    let (bindings, evaluator) = {
        let locked = document.lock().unwrap();
        let bindings = locked.script_bindings().ok_or_else(|| {
            JsError::thrown(interfaces::type_error("DOMParser has no document bindings"))
        })?;
        (bindings, locked.event_evaluator.clone())
    };
    crate::node::new_document(
        &source,
        bindings,
        Value::String("about:blank".into()),
        evaluator,
    )
}

/// Registers the `DOMParser` constructor as a global and `window` property.
pub(crate) fn register(realm: &mut Realm, document: &Arc<Mutex<Document>>) -> JsResult<()> {
    let document = Arc::clone(document);
    let construct: js::HostFunction = Arc::new(move |_| {
        let parser = Object::with_prototype(Some(interfaces::shared_prototype("DOMParser")));
        let document = Arc::clone(&document);
        parser.set_method(
            "parseFromString",
            Arc::new(move |arguments| parse_from_string(&document, arguments)),
        );
        Ok(Value::Object(parser))
    });
    let (constructor, _) = interfaces::define("DOMParser", None, Some(construct));
    interfaces::attach(&constructor, &interfaces::shared_prototype("DOMParser"));
    interfaces::expose(realm, "DOMParser", Value::Function(constructor))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use js::{Realm, Value};

    fn realm() -> Realm {
        let mut realm = Realm::new();
        crate::register_window_with_url(&mut realm, "https://example.test/").unwrap();
        let document = crate::Document::from_html_document(&html::parse_raw_html("<p></p>"));
        crate::register_shared_document_with_location(
            &mut realm,
            Arc::new(Mutex::new(document)),
            js::Object::new(),
        )
        .unwrap();
        realm
    }

    #[test]
    fn parses_html_into_an_inert_document() {
        let realm = realm();
        assert_eq!(
            realm.evaluate_script(
                "window.ran = false;\
                 var d = new DOMParser().parseFromString(\
                   '<!DOCTYPE html><title>T</title><div id=a class=x>hi</div><script>window.ran = true</script>', 'text/html');\
                 [d !== document, d.title, d.querySelector('#a').textContent, d.body.children.length,\
                  d.documentElement.tagName, d.querySelector('.x') instanceof HTMLElement,\
                  document.querySelector('#a') === null, window.ran, new DOMParser() instanceof DOMParser].join()"
            ),
            Ok(Value::String("true,T,hi,2,HTML,true,true,false,true".into()))
        );
    }

    #[test]
    fn xml_types_use_the_html_parser_and_reject_unknown_types() {
        let realm = realm();
        assert_eq!(
            realm.evaluate_script(
                "var p = new DOMParser();\
                 var ok = p.parseFromString('<root><item>1</item></root>', 'text/xml');\
                 var bad = p.parseFromString('not xml', 'application/xml');\
                 var err; try { p.parseFromString('x', 'text/plain'); } catch (e) { err = e.name; }\
                 [ok.querySelector('item').textContent, bad.querySelector('parsererror') !== null, err].join()"
            ),
            Ok(Value::String("1,true,TypeError".into()))
        );
    }
}
