//! `Element.attachShadow()`, `Element.shadowRoot`, and the `ShadowRoot`
//! interface on script element wrappers.

use std::sync::{Arc, Mutex};

use html::{Namespace, NodeKind};
use js::{JsError, Object, Value};

use crate::document::Document;
use crate::element::{Element, wrap_element};

/// Local names of built-in elements that may host a shadow root (DOM
/// Standard, "valid shadow host name"). Valid custom element names (those
/// containing a hyphen) are also allowed.
const SHADOW_HOSTS: &[&str] = &[
    "article",
    "aside",
    "blockquote",
    "body",
    "div",
    "footer",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "main",
    "nav",
    "p",
    "section",
    "span",
];

fn thrown(name: &str, message: &str) -> JsError {
    let exception = Object::new();
    exception.set("name", Value::String(name.to_owned()));
    exception.set("message", Value::String(message.to_owned()));
    JsError::thrown(Value::Object(exception))
}

/// Gives a shadow root `innerHTML`, `querySelector`, and `querySelectorAll`
/// over its own fragment subtree (fragments do not provide them natively).
fn define_root_members(root: &Object, fragment: html::NodeID, document: &Arc<Mutex<Document>>) {
    let get_document = document.clone();
    let set_document = document.clone();
    root.define_accessor(
        "innerHTML",
        Arc::new(move || {
            let html = get_document.lock().unwrap().inner_html_of(fragment);
            Ok(Value::String(html.unwrap_or_default()))
        }),
        Some(Arc::new(move |value| {
            let markup = match value {
                Value::Null => String::new(),
                other => other.to_string(),
            };
            set_document
                .lock()
                .unwrap()
                .set_inner_html(fragment, &markup)
                .map_err(|error| JsError::new(error.to_string()))
        })),
    );
    for (name, all) in [("querySelector", false), ("querySelectorAll", true)] {
        let query_document = document.clone();
        root.set_method(
            name,
            Arc::new(move |arguments| {
                let Some(selector) = arguments.first() else {
                    return Err(thrown("TypeError", "expects a selector string"));
                };
                let matches = query_document
                    .lock()
                    .unwrap()
                    .query_selector_all_within(fragment, &selector.to_string())
                    .map_err(|error| JsError::new(format!("SyntaxError: {error}")))?;
                if !all {
                    return match matches.first() {
                        Some(found) => wrap_element(&query_document, *found),
                        None => Ok(Value::Null),
                    };
                }
                let list = Object::new();
                for (index, matched) in matches.iter().enumerate() {
                    list.set(index.to_string(), wrap_element(&query_document, *matched)?);
                }
                list.set("length", Value::Number(matches.len() as f64));
                Ok(Value::Array(list))
            }),
        );
    }
}

/// Installs `Element.attachShadow(init)` and the `Element.shadowRoot` getter
/// on the wrapper `object` for `element`.
///
/// `attachShadow({ mode })` creates a `ShadowRoot` (a `DocumentFragment`
/// wrapper whose prototype is `ShadowRoot.prototype`, with `host` and `mode`
/// properties) and returns it. It throws a `TypeError` when `mode` is not
/// `"open"` or `"closed"`, and a `NotSupportedError` when the element is not
/// a valid shadow host or already has a shadow root. `shadowRoot` returns the
/// root for `"open"` mode and `null` for `"closed"` mode or when none exists.
///
/// Limitation: this is a minimal Shadow DOM. The shadow tree is a detached
/// fragment owned by the host. It is NOT part of the composed tree: shadow
/// content is not rendered, not styled, not reachable by document selectors,
/// and `<slot>` elements are not assigned light children. `delegatesFocus`,
/// `slotAssignment`, and `clonable` options are ignored.
pub(super) fn install(object: &Object, element: &Element, document: &Arc<Mutex<Document>>) {
    let node = element.node;
    let valid_host = element.namespace == Namespace::Html
        && (SHADOW_HOSTS.contains(&element.local_name.as_str())
            || (element.local_name.contains('-')
                && element
                    .local_name
                    .bytes()
                    .next()
                    .is_some_and(|byte| byte.is_ascii_lowercase())));
    // The attached root's wrapper and whether its mode is "open".
    let state: Arc<Mutex<Option<(Object, bool)>>> = Arc::new(Mutex::new(None));

    let attach_state = state.clone();
    let attach_document = document.clone();
    object.set_method(
        "attachShadow",
        Arc::new(move |arguments| {
            let mode = match arguments.first() {
                Some(Value::Object(init)) => init
                    .get("mode")
                    .map(|mode| mode.to_string())
                    .unwrap_or_default(),
                _ => {
                    return Err(JsError::new(
                        "TypeError: Element.attachShadow() expects an init dictionary with a mode",
                    ));
                }
            };
            if mode != "open" && mode != "closed" {
                return Err(thrown(
                    "TypeError",
                    &format!("'{mode}' is not a valid ShadowRootMode"),
                ));
            }
            if !valid_host {
                return Err(thrown(
                    "NotSupportedError",
                    "This element does not support attachShadow",
                ));
            }
            let mut slot = attach_state.lock().unwrap();
            if slot.is_some() {
                return Err(thrown(
                    "NotSupportedError",
                    "Shadow root cannot be created on a host which already hosts a shadow tree",
                ));
            }
            let fragment = attach_document
                .lock()
                .unwrap()
                .source_document
                .as_mut()
                .unwrap()
                .push_node(NodeKind::DocumentFragment);
            let Value::Object(root) = crate::node::wrap(&attach_document, fragment)? else {
                return Ok(Value::Null);
            };
            let prototype = attach_document
                .lock()
                .unwrap()
                .script_bindings()
                .and_then(|bindings| bindings.interfaces.get("ShadowRoot"));
            if let Some(prototype) = prototype {
                crate::interfaces::adopt(&root, &prototype);
            }
            define_root_members(&root, fragment, &attach_document);
            root.set_read_only("mode", Value::String(mode.clone()));
            let host_document = attach_document.clone();
            root.define_accessor(
                "host",
                Arc::new(move || wrap_element(&host_document, node)),
                None,
            );
            *slot = Some((root.clone(), mode == "open"));
            Ok(Value::Object(root))
        }),
    );

    object.define_accessor(
        "shadowRoot",
        Arc::new(move || {
            Ok(match &*state.lock().unwrap() {
                Some((root, true)) => Value::Object(root.clone()),
                _ => Value::Null,
            })
        }),
        None,
    );
}

#[cfg(test)]
mod tests {
    use html::parse_raw_html;
    use js::{Realm, Value};

    use crate::document::{Document, register_document};

    fn eval(markup: &str, script: &str) -> Value {
        let mut realm = Realm::new();
        register_document(
            &mut realm,
            Document::from_html_document(&parse_raw_html(markup)),
        )
        .unwrap();
        realm
            .evaluate_script(script)
            .unwrap_or_else(|error| panic!("{script}: {error:?}"))
    }

    fn string(value: &str) -> Value {
        Value::String(value.to_owned())
    }

    #[test]
    fn open_shadow_root_is_exposed_and_usable() {
        assert_eq!(
            eval(
                "<div id='h'><b>light</b></div>",
                "var h = document.getElementById('h'); \
                 var before = h.shadowRoot; \
                 var r = h.attachShadow({mode: 'open'}); \
                 var s = document.createElement('span'); s.id = 'in'; r.appendChild(s); \
                 [before === null, h.shadowRoot === r, r.mode, r.host === h, \
                  r instanceof ShadowRoot, r instanceof DocumentFragment, \
                  r.nodeType, r.querySelector('#in') === s, \
                  document.getElementById('in') === null, h.children.length].join()"
            ),
            string("true,true,open,true,true,true,11,true,true,1")
        );
    }

    #[test]
    fn closed_shadow_root_is_hidden_from_shadow_root_getter() {
        assert_eq!(
            eval(
                "<section id='h'></section>",
                "var h = document.getElementById('h'); \
                 var r = h.attachShadow({mode: 'closed'}); \
                 [h.shadowRoot, r.mode].join()"
            ),
            string(",closed")
        );
    }

    #[test]
    fn attach_shadow_rejects_duplicates_bad_hosts_and_bad_modes() {
        assert_eq!(
            eval(
                "<div id='d'></div><input id='i'><x-foo id='c'></x-foo>",
                "function name(f) { try { f(); return 'ok'; } catch (e) { return e.name || String(e); } } \
                 var d = document.getElementById('d'); \
                 d.attachShadow({mode: 'open'}); \
                 [name(function () { d.attachShadow({mode: 'open'}); }), \
                  name(function () { document.getElementById('i').attachShadow({mode: 'open'}); }), \
                  name(function () { document.getElementById('c').attachShadow({mode: 'open'}); }), \
                  name(function () { document.createElement('p').attachShadow({mode: 'x'}); })].join()"
            ),
            string("NotSupportedError,NotSupportedError,ok,TypeError")
        );
    }

    #[test]
    fn shadow_root_supports_inner_html() {
        assert_eq!(
            eval(
                "<div id='h'></div>",
                "var r = document.getElementById('h').attachShadow({mode: 'open'}); \
                 r.innerHTML = '<p class=a>x</p>'; \
                 r.querySelector('.a').textContent"
            ),
            string("x")
        );
    }
}
