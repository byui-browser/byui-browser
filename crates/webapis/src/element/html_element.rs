//! Common `Element`/`HTMLElement` members on script element wrappers:
//! reflected `id`, `title`, `lang`, `dir`, `hidden`, and `name`;
//! `removeAttribute()` and `toggleAttribute()`; `click()`;
//! `getBoundingClientRect()`/`getClientRects()`; `HTMLImageElement`'s
//! `src`/`alt`/`width`/`height`/`complete`; and the event handler
//! attributes (`onclick` and friends, see [`crate::event_handler`]).
//!
//! Limitations:
//! - `click()` dispatches a bubbling, cancelable `click` event and runs the
//!   same activation behavior as a user click (hyperlinks, submit and reset
//!   buttons, checkboxes, radios); see `crate::element::activation`.
//! - `getBoundingClientRect()` uses the connected block-box geometry exposed by
//!   [`Document::bounding_client_rect`]. Inline fragmentation, scrolling, and
//!   normal-flow placement are not modeled yet, so those positions remain at
//!   the viewport origin.
//! - `getClientRects()` exposes one origin-based rectangle for the supported
//!   CSS client box. It returns an array-like `DOMRectList` object, but cannot
//!   expose multiple inline fragments until script bindings can read layout.
//! - `offsetTop` reports the supported block-flow position from the Command
//!   Node geometry model; detached, inline, and `display: none` elements
//!   report 0, and percentage/intrinsic layout is not represented.
//! - `offsetLeft` reports the supported block-flow position from the Command
//!   Node geometry model; detached, body, inline, and `display: none` elements
//!   report 0, and percentage/intrinsic layout is not represented.
//! - `<img>` `width`/`height` reflect the content attributes (0 when absent)
//!   because image dimensions are not decoded here; `complete` is `true` and
//!   `naturalWidth`/`naturalHeight` are 0.

use std::sync::{Arc, Mutex};

use html::{Namespace, NodeID};
use js::{JsError, JsResult, Object, Value};

use crate::document::Document;
use crate::element::Element;
use crate::event::{dispatch_event_at, event_target_for};
use crate::event_constructors::mouse_event_constructor;
use crate::event_handler::{
    BODY_WINDOW_HANDLERS, GLOBAL_EVENT_HANDLERS, HandlerContext, define_forwarding_handlers,
    define_handlers,
};

use super::wrap_element;

/// Elements with a reflected `name` attribute other than `<input>`, whose
/// binding defines its own.
const NAMED_ELEMENTS: &[&str] = &[
    "a", "button", "embed", "fieldset", "form", "iframe", "img", "map", "meta", "object", "output",
    "param", "select", "slot", "textarea",
];

/// Installs the members described in the module documentation.
pub(super) fn install(object: &Object, element: &Element, document: &Arc<Mutex<Document>>) {
    let node = element.node;
    for name in ["id", "title", "lang", "dir"] {
        reflect_string(object, name, name, node, document);
    }
    reflect_boolean(object, "hidden", "hidden", node, document);
    if element.namespace == Namespace::Html && NAMED_ELEMENTS.contains(&element.local_name.as_str())
    {
        reflect_string(object, "name", "name", node, document);
    }
    if element.namespace == Namespace::Html && element.local_name == "img" {
        install_image(object, node, document);
    }
    install_attribute_methods(object, node, document);
    install_click(object, node, document);
    install_geometry(object, node, document);
    install_event_handlers(object, element, document);
}

fn attribute_value(document: &Arc<Mutex<Document>>, node: NodeID, name: &str) -> Option<String> {
    document
        .lock()
        .unwrap()
        .element_snapshot(node)
        .and_then(|element| element.get_attribute(name).map(str::to_owned))
}

/// Applies ECMAScript `ToBoolean`.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Undefined | Value::Null => false,
        Value::Boolean(value) => *value,
        Value::Number(value) => *value != 0.0 && !value.is_nan(),
        Value::String(value) => !value.is_empty(),
        Value::Function(_) | Value::Object(_) | Value::Array(_) => true,
    }
}

/// Reflects a DOMString content attribute; a missing attribute reads as "".
fn reflect_string(
    object: &Object,
    property: &str,
    attribute: &'static str,
    node: NodeID,
    document: &Arc<Mutex<Document>>,
) {
    let getter_document = Arc::clone(document);
    let setter_document = Arc::clone(document);
    object.define_accessor(
        property,
        Arc::new(move || {
            Ok(Value::String(
                attribute_value(&getter_document, node, attribute).unwrap_or_default(),
            ))
        }),
        Some(Arc::new(move |value| {
            setter_document
                .lock()
                .unwrap()
                .set_attribute(node, attribute, &value.to_string())
                .map(|_| ())
        })),
    );
}

/// Reflects a boolean (presence-only) content attribute.
fn reflect_boolean(
    object: &Object,
    property: &str,
    attribute: &'static str,
    node: NodeID,
    document: &Arc<Mutex<Document>>,
) {
    let getter_document = Arc::clone(document);
    let setter_document = Arc::clone(document);
    object.define_accessor(
        property,
        Arc::new(move || {
            Ok(Value::Boolean(
                attribute_value(&getter_document, node, attribute).is_some(),
            ))
        }),
        Some(Arc::new(move |value| {
            let mut document = setter_document.lock().unwrap();
            if truthy(&value) {
                document.set_attribute(node, attribute, "").map(|_| ())
            } else {
                document.remove_attribute(node, attribute).map(|_| ())
            }
        })),
    );
}

/// Reflects a non-negative integer content attribute, reading 0 when it is
/// absent or invalid.
fn reflect_unsigned(
    object: &Object,
    property: &str,
    attribute: &'static str,
    node: NodeID,
    document: &Arc<Mutex<Document>>,
) {
    let getter_document = Arc::clone(document);
    let setter_document = Arc::clone(document);
    object.define_accessor(
        property,
        Arc::new(move || {
            let value = attribute_value(&getter_document, node, attribute)
                .and_then(|value| value.trim().parse::<u32>().ok())
                .unwrap_or(0);
            Ok(Value::Number(f64::from(value)))
        }),
        Some(Arc::new(move |value| {
            let number = match value {
                Value::Number(number) => number,
                other => other.to_string().trim().parse().unwrap_or(0.0),
            };
            let number = if number.is_finite() && number > 0.0 {
                number.trunc() as u32
            } else {
                0
            };
            setter_document
                .lock()
                .unwrap()
                .set_attribute(node, attribute, &number.to_string())
                .map(|_| ())
        })),
    );
}

/// Installs the `HTMLImageElement` members. Setting `src` only updates the
/// content attribute; it does not fetch the image.
fn install_image(object: &Object, node: NodeID, document: &Arc<Mutex<Document>>) {
    for name in [
        "src",
        "alt",
        "srcset",
        "sizes",
        "crossOrigin",
        "decoding",
        "loading",
    ] {
        let attribute = match name {
            "crossOrigin" => "crossorigin",
            other => other,
        };
        reflect_string(object, name, attribute, node, document);
    }
    reflect_unsigned(object, "width", "width", node, document);
    reflect_unsigned(object, "height", "height", node, document);
    object.set_read_only("complete", Value::Boolean(true));
    object.set_read_only("naturalWidth", Value::Number(0.0));
    object.set_read_only("naturalHeight", Value::Number(0.0));
    object.set_method(
        "decode",
        Arc::new(|_| Ok(crate::fetch::fulfilled(Value::Undefined))),
    );
}

fn install_attribute_methods(object: &Object, node: NodeID, document: &Arc<Mutex<Document>>) {
    let remove_document = Arc::clone(document);
    object.set_method(
        "removeAttribute",
        Arc::new(move |arguments| {
            let Some(name) = arguments.first() else {
                return Err(JsError::new(
                    "TypeError: Element.removeAttribute() requires 1 argument",
                ));
            };
            remove_document
                .lock()
                .unwrap()
                .remove_attribute(node, &name.to_string().to_ascii_lowercase())?;
            Ok(Value::Undefined)
        }),
    );
    let toggle_document = Arc::clone(document);
    object.set_method(
        "toggleAttribute",
        Arc::new(move |arguments| {
            let Some(name) = arguments.first() else {
                return Err(JsError::new(
                    "TypeError: Element.toggleAttribute() requires 1 argument",
                ));
            };
            let name = name.to_string().to_ascii_lowercase();
            let present = attribute_value(&toggle_document, node, &name).is_some();
            let wanted = match arguments.get(1) {
                Some(Value::Undefined) | None => !present,
                Some(force) => truthy(force),
            };
            let mut document = toggle_document.lock().unwrap();
            if wanted && !present {
                document.set_attribute(node, &name, "")?;
            } else if !wanted && present {
                document.remove_attribute(node, &name)?;
            }
            Ok(Value::Boolean(wanted))
        }),
    );
}

fn install_click(object: &Object, node: NodeID, document: &Arc<Mutex<Document>>) {
    let document = Arc::clone(document);
    object.set_method(
        "click",
        Arc::new(move |_| {
            click_element(&document, node)?;
            Ok(Value::Undefined)
        }),
    );
}

/// Runs `HTMLElement.click()` for `node`: dispatches a synthetic `click` and
/// runs its activation behavior when the event was not canceled.
pub(crate) fn click_element(document: &Arc<Mutex<Document>>, node: NodeID) -> JsResult<bool> {
    let disabled = {
        let locked = document.lock().unwrap();
        locked.element_snapshot(node).is_some_and(|element| {
            matches!(
                element.local_name.as_str(),
                "button" | "input" | "select" | "textarea"
            ) && element.get_attribute("disabled").is_some()
        })
    };
    if disabled {
        return Ok(false);
    }
    let Value::Object(target) = wrap_element(document, node)? else {
        return Ok(false);
    };
    let init = Object::new();
    init.set("bubbles", Value::Boolean(true));
    init.set("cancelable", Value::Boolean(true));
    init.set("composed", Value::Boolean(true));
    init.set("detail", Value::Number(1.0));
    let event = mouse_event_constructor(&[Value::String("click".into()), Value::Object(init)])?;
    // Same activation steps as a user click: checkboxes and radios toggle
    // before listeners run, and links, submit, and reset buttons act after.
    let activation = {
        let live = document.lock().unwrap();
        crate::element::activation_target(&live, node)
    };
    let pre_activation = activation
        .map(|node| crate::element::pre_activate(document, node))
        .unwrap_or(crate::element::PreActivation::None);
    let snapshot = document.lock().unwrap().clone();
    let not_canceled = dispatch_event_at(&snapshot, Some(node), &target, &[event])?;
    let not_canceled = matches!(not_canceled, Value::Boolean(true));
    if let Some(activation) = activation {
        if not_canceled {
            crate::element::activate(
                document,
                activation,
                pre_activation,
                crate::event::ClickModifiers::default(),
            )?;
        } else {
            crate::element::cancel_activation(document, activation, pre_activation);
        }
    }
    Ok(not_canceled)
}

fn install_geometry(object: &Object, node: NodeID, document: &Arc<Mutex<Document>>) {
    let rect_document = Arc::clone(document);
    object.set_method(
        "getBoundingClientRect",
        Arc::new(move |_| {
            let bounds = rect_document.lock().unwrap().bounding_client_rect(node);
            Ok(Value::Object(rect(
                bounds.x,
                bounds.y,
                bounds.width,
                bounds.height,
            )))
        }),
    );
    let rects_document = Arc::clone(document);
    object.set_method(
        "getClientRects",
        Arc::new(move |_| {
            let bounds = rects_document.lock().unwrap().client_rects(node);
            let list = Object::new();
            let count = bounds.len();
            for (index, bounds) in bounds.into_iter().enumerate() {
                let value = Value::Object(rect(bounds.x, bounds.y, bounds.width, bounds.height));
                list.set(index.to_string(), value);
            }
            let items = list.clone();
            list.set_method(
                "item",
                Arc::new(move |arguments| {
                    let index = arguments
                        .first()
                        .and_then(|value| value.to_string().parse::<usize>().ok());
                    Ok(index
                        .and_then(|index| items.get(&index.to_string()))
                        .unwrap_or(Value::Null))
                }),
            );
            list.set("length", Value::Number(count as f64));
            Ok(Value::Object(list))
        }),
    );
    let offset_document = Arc::clone(document);
    object.define_accessor(
        "offsetTop",
        Arc::new(move || {
            let offset = offset_document.lock().unwrap().offset_top(node);
            Ok(Value::Number(offset))
        }),
        None,
    );
    let offset_document = Arc::clone(document);
    object.define_accessor(
        "offsetLeft",
        Arc::new(move || {
            let offset = offset_document.lock().unwrap().offset_left(node);
            Ok(Value::Number(offset))
        }),
        None,
    );
    object.set_method(
        "scrollIntoView",
        Arc::new(|_| {
            log::debug!("Element.scrollIntoView() is a no-op without page scrolling");
            Ok(Value::Undefined)
        }),
    );
}

/// Builds a `DOMRect`-shaped object at the origin with the given size.
fn rect(x: f64, y: f64, width: f64, height: f64) -> Object {
    let rect = Object::new();
    for (name, value) in [
        ("x", x),
        ("y", y),
        ("top", y),
        ("left", x),
        ("width", width),
        ("height", height),
        ("right", x + width),
        ("bottom", y + height),
    ] {
        rect.set(name, Value::Number(value));
    }
    let json = rect.clone();
    rect.set_method("toJSON", Arc::new(move |_| Ok(Value::Object(json.clone()))));
    rect
}

/// Installs the `on*` event handler IDL attributes.
fn install_event_handlers(object: &Object, element: &Element, document: &Arc<Mutex<Document>>) {
    let node = element.node;
    let (target, evaluator, bindings) = {
        let locked = document.lock().unwrap();
        (
            event_target_for(&locked, Some(node)),
            locked.event_evaluator.clone(),
            locked.script_bindings(),
        )
    };
    // Read `defaultView` without holding the document lock: a missing
    // property falls through to the document's named-access hook, which
    // locks the document itself.
    let window = bindings.and_then(|bindings| match bindings.document.get_own("defaultView") {
        Some(Value::Object(window)) => Some(window),
        _ => None,
    });
    let context = HandlerContext::new(target, evaluator);
    let is_body = element.namespace == Namespace::Html && element.local_name == "body";
    match (&window, is_body) {
        (Some(window), true) => {
            let own: Vec<&str> = GLOBAL_EVENT_HANDLERS
                .iter()
                .copied()
                .filter(|name| !BODY_WINDOW_HANDLERS.contains(name))
                .collect();
            define_handlers(object, &context, &own);
            define_forwarding_handlers(object, window, BODY_WINDOW_HANDLERS);
        }
        _ => define_handlers(object, &context, GLOBAL_EVENT_HANDLERS),
    }
}

#[cfg(test)]
mod tests {
    use html::parse_raw_html;
    use js::{Realm, Value};

    use crate::document::{Document, register_document};

    fn realm_with(markup: &str) -> Realm {
        let mut realm = Realm::new();
        crate::register_window(&mut realm).unwrap();
        register_document(
            &mut realm,
            Document::from_html_document(&parse_raw_html(markup)),
        )
        .unwrap();
        realm
    }

    fn eval(realm: &Realm, script: &str) -> Value {
        realm
            .evaluate_script(script)
            .unwrap_or_else(|error| panic!("{script}: {error:?}"))
    }

    #[test]
    fn reflected_attributes_and_attribute_methods() {
        let realm = realm_with("<div id='d' title='t'></div><img id='i' width='5'>");
        assert_eq!(
            eval(
                &realm,
                "var d = document.getElementById('d'); d.id + d.title + d.hidden + ',' +\
                 (d.hidden = true, d.getAttribute('hidden')) + ',' +\
                 (d.removeAttribute('title'), d.getAttribute('title')) + ',' +\
                 d.toggleAttribute('data-x') + d.hasAttribute('data-x') + ',' +\
                 document.getElementById('i').width + ',' +\
                 (document.getElementById('i').src = '/a.png', document.getElementById('i').getAttribute('src'))"
            ),
            Value::String("dtfalse,,null,truetrue,5,/a.png".into())
        );
    }

    #[test]
    fn onclick_property_runs_with_element_this_and_can_cancel() {
        let realm = realm_with(
            "<form name='f'><input name='q' value='v'><button id='b'>go</button></form>",
        );
        assert_eq!(
            eval(
                &realm,
                "var log = ''; var b = document.getElementById('b');\
                 b.addEventListener('click', function () { log += 'listener;'; });\
                 b.onclick = function (event) { log += (this === b) + ':' + document.f.q.value + ';';\
                   return false; };\
                 b.onclick = b.onclick;\
                 var result = b.dispatchEvent(new MouseEvent('click', {cancelable: true}));\
                 log + result + ',' + typeof b.onclick"
            ),
            Value::String("listener;true:v;false,function".into())
        );
        assert_eq!(
            eval(
                &realm,
                "b.onclick = null; log = ''; b.click(); log + ',' + b.onclick"
            ),
            Value::String("listener;,null".into())
        );
    }

    #[test]
    fn content_attribute_handlers_compile_on_dispatch() {
        let realm =
            realm_with("<button id='b' onclick='window.hit = this.id; return false'>x</button>");
        assert_eq!(
            eval(
                &realm,
                "var b = document.getElementById('b'); var r = b.dispatchEvent(new Event('click', {cancelable: true}));\
                 window.hit + ',' + r + ',' + typeof b.onclick"
            ),
            Value::String("b,false,function".into())
        );
    }

    #[test]
    fn body_onload_forwards_to_window() {
        let realm = realm_with("<body></body>");
        assert_eq!(
            eval(
                &realm,
                "var f = function () {}; document.body.onload = f; (window.onload === f) + ',' + (document.body.onload === f)"
            ),
            Value::String("true,true".into())
        );
    }

    #[test]
    fn get_bounding_client_rect_reports_client_size_at_origin() {
        let realm = realm_with("<div id='d' style='width: 10px; height: 4px'></div>");
        assert_eq!(
            eval(
                &realm,
                "var r = document.getElementById('d').getBoundingClientRect(); r.width + ',' + r.height + ',' + r.top"
            ),
            Value::String("10,4,0".into())
        );
    }

    #[test]
    fn get_bounding_client_rect_reports_border_box_and_position() {
        let realm = realm_with(
            "<div id='d' style='position: absolute; left: 12px; top: 7px; width: 10px; height: 4px; padding: 2px; border: 1px solid black'></div>",
        );
        assert_eq!(
            eval(
                &realm,
                "var r = document.getElementById('d').getBoundingClientRect(); [r.x,r.y,r.width,r.height,r.left,r.top,r.right,r.bottom].join(',')"
            ),
            Value::String("12,7,16,10,12,7,28,17".into())
        );
    }

    #[test]
    fn get_client_rects_returns_a_dom_rect_list_shape() {
        let realm = realm_with(
            "<div id='box' style='width: 10px; height: 4px'></div>\
             <div id='hidden' style='display: none; width: 10px; height: 4px'></div>",
        );
        assert_eq!(
            eval(
                &realm,
                "var list = document.getElementById('box').getClientRects(); var r = list.item(0); Array.isArray(list) + ',' + list.length + ',' + r.width + ',' + r.height + ',' + (list.item(1) === null)"
            ),
            Value::String("false,1,10,4,true".into())
        );
        assert_eq!(
            eval(
                &realm,
                "document.getElementById('hidden').getClientRects().length"
            ),
            Value::Number(0.0)
        );
    }

    #[test]
    fn get_client_rects_includes_zero_size_block_boxes() {
        let realm = realm_with("<div id='zero' style='width: 0px; height: 0px'></div>");
        assert_eq!(
            eval(
                &realm,
                "var list = document.getElementById('zero').getClientRects(); list.length + ',' + list.item(0).width + ',' + list.item(0).height"
            ),
            Value::String("1,0,0".into())
        );
    }

    #[test]
    fn get_bounding_client_rect_returns_zero_size_fragment() {
        let realm = realm_with("<div id='zero' style='width: 0px; height: 0px'></div>");
        assert_eq!(
            eval(
                &realm,
                "var r = document.getElementById('zero').getBoundingClientRect(); r.width + ',' + r.height"
            ),
            Value::String("0,0".into())
        );
    }

    #[test]
    fn get_client_rects_keeps_zero_sized_block_fragment() {
        let realm = realm_with("<div id='zero' style='width: 0; height: 0'></div>");
        assert_eq!(
            eval(
                &realm,
                "var e = document.getElementById('zero'); var list = e.getClientRects(); var r = list.item(0); list.length + ',' + r.width + ',' + r.height + ',' + e.getBoundingClientRect().width + ',' + e.getBoundingClientRect().height"
            ),
            Value::String("1,0,0,0,0".into())
        );
    }

    #[test]
    fn offset_left_reports_body_and_absolute_positions() {
        let realm = realm_with(
            "<body><div id='positioned' style='position: absolute; left: 37px'></div></body>",
        );
        assert_eq!(
            eval(
                &realm,
                "document.body.offsetLeft + ',' + document.getElementById('positioned').offsetLeft"
            ),
            Value::String("0,37".into())
        );
    }

    #[test]
    fn offset_left_reports_block_flow_position_from_offset_parent() {
        let realm = realm_with(
            "<body><div id='parent' style='position: relative'><div style='width: 7px'></div><div id='child' style='width: 2px; margin-left: 4px'></div></div></body>",
        );
        assert_eq!(
            eval(&realm, "document.getElementById('child').offsetLeft"),
            Value::Number(11.0)
        );
    }

    #[test]
    fn offset_left_is_zero_without_a_css_box() {
        let realm = realm_with(
            "<div id='hidden' style='display: none; margin-left: 10px'></div><span id='inline' style='display: inline; margin-left: 10px'></span>",
        );
        assert_eq!(
            eval(
                &realm,
                "document.getElementById('hidden').offsetLeft + ',' + document.getElementById('inline').offsetLeft"
            ),
            Value::String("0,0".into())
        );
    }

    #[test]
    fn offset_top_reports_block_flow_position_from_offset_parent() {
        let realm = realm_with(
            "<body><div id='parent' style='position: relative; padding-top: 3px'><div style='height: 7px'></div><div id='child' style='height: 2px; margin-top: 4px'></div></div></body>",
        );
        assert_eq!(
            eval(&realm, "document.getElementById('child').offsetTop"),
            Value::Number(11.0)
        );
    }

    #[test]
    fn offset_top_is_zero_without_a_css_box() {
        let realm = realm_with(
            "<div id='hidden' style='display: none; margin-top: 10px'></div><span id='inline' style='display: inline; margin-top: 10px'></span>",
        );
        assert_eq!(
            eval(
                &realm,
                "document.getElementById('hidden').offsetTop + ',' + document.getElementById('inline').offsetTop"
            ),
            Value::String("0,0".into())
        );
    }

    #[test]
    fn offset_top_is_zero_for_body() {
        let realm = realm_with("<body style='position: relative; top: 24px'></body>");
        assert_eq!(eval(&realm, "document.body.offsetTop"), Value::Number(0.0));
    }

    #[test]
    fn offset_top_uses_positioned_coordinates_and_margin() {
        let realm = realm_with(
            "<body><div id='parent' style='position: relative; padding-top: 8px'>\
             <div id='absolute' style='position: absolute; top: 11px; margin-top: 3px'></div>\
             <div id='relative' style='position: relative; top: 5px; height: 2px'></div>\
             </div><div id='fixed' style='position: fixed; top: 13px; margin-top: 2px'></div></body>",
        );
        assert_eq!(
            eval(
                &realm,
                "document.getElementById('absolute').offsetTop + ',' +\
                 document.getElementById('relative').offsetTop + ',' +\
                 document.getElementById('fixed').offsetTop"
            ),
            Value::String("14,5,15".into())
        );
    }
}
