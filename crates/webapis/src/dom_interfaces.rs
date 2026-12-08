//! The DOM interface hierarchy below `Node`: `HTMLElement` and its per-tag
//! subclasses, `SVGElement`, `CharacterData`/`Text`/`Comment`,
//! `DocumentFragment`, and `HTMLDocument`.
//!
//! Each interface is a global constructor with a `prototype` chained to its
//! parent, so `document.body instanceof HTMLBodyElement`,
//! `HTMLElement.prototype.click`, and `class X extends HTMLElement` work.
//! Element wrappers take the prototype of their tag's interface when they are
//! created (see [`crate::interfaces::adopt`]).
//!
//! Limitations: only the interfaces listed in [`HTML_INTERFACES`] exist;
//! other HTML tags use `HTMLElement` (custom and unknown elements alike, so
//! `HTMLUnknownElement` is never used), and SVG elements other than `<svg>`
//! and `<path>` use `SVGElement`'s graphics subclass.

use std::collections::HashMap;
use std::sync::Arc;

use html::Namespace;
use js::{Object, Realm, Value};

use crate::interfaces;

/// Per-tag HTML element interfaces: `(interface, parent, tags)`.
pub(crate) const HTML_INTERFACES: &[(&str, &str, &[&str])] = &[
    ("HTMLAnchorElement", "HTMLElement", &["a"]),
    ("HTMLAreaElement", "HTMLElement", &["area"]),
    ("HTMLMediaElement", "HTMLElement", &[]),
    ("HTMLAudioElement", "HTMLMediaElement", &["audio"]),
    ("HTMLVideoElement", "HTMLMediaElement", &["video"]),
    ("HTMLBaseElement", "HTMLElement", &["base"]),
    ("HTMLBodyElement", "HTMLElement", &["body"]),
    ("HTMLBRElement", "HTMLElement", &["br"]),
    ("HTMLButtonElement", "HTMLElement", &["button"]),
    ("HTMLCanvasElement", "HTMLElement", &["canvas"]),
    ("HTMLDataElement", "HTMLElement", &["data"]),
    ("HTMLDataListElement", "HTMLElement", &["datalist"]),
    ("HTMLDetailsElement", "HTMLElement", &["details"]),
    ("HTMLDialogElement", "HTMLElement", &["dialog"]),
    ("HTMLDivElement", "HTMLElement", &["div"]),
    ("HTMLDListElement", "HTMLElement", &["dl"]),
    ("HTMLEmbedElement", "HTMLElement", &["embed"]),
    ("HTMLFieldSetElement", "HTMLElement", &["fieldset"]),
    ("HTMLFormElement", "HTMLElement", &["form"]),
    (
        "HTMLHeadingElement",
        "HTMLElement",
        &["h1", "h2", "h3", "h4", "h5", "h6"],
    ),
    ("HTMLHeadElement", "HTMLElement", &["head"]),
    ("HTMLHRElement", "HTMLElement", &["hr"]),
    ("HTMLHtmlElement", "HTMLElement", &["html"]),
    ("HTMLIFrameElement", "HTMLElement", &["iframe"]),
    ("HTMLImageElement", "HTMLElement", &["img"]),
    ("HTMLInputElement", "HTMLElement", &["input"]),
    ("HTMLLabelElement", "HTMLElement", &["label"]),
    ("HTMLLegendElement", "HTMLElement", &["legend"]),
    ("HTMLLIElement", "HTMLElement", &["li"]),
    ("HTMLLinkElement", "HTMLElement", &["link"]),
    ("HTMLMapElement", "HTMLElement", &["map"]),
    ("HTMLMenuElement", "HTMLElement", &["menu"]),
    ("HTMLMetaElement", "HTMLElement", &["meta"]),
    ("HTMLMeterElement", "HTMLElement", &["meter"]),
    ("HTMLModElement", "HTMLElement", &["del", "ins"]),
    ("HTMLObjectElement", "HTMLElement", &["object"]),
    ("HTMLOListElement", "HTMLElement", &["ol"]),
    ("HTMLOptGroupElement", "HTMLElement", &["optgroup"]),
    ("HTMLOptionElement", "HTMLElement", &["option"]),
    ("HTMLOutputElement", "HTMLElement", &["output"]),
    ("HTMLParagraphElement", "HTMLElement", &["p"]),
    ("HTMLPictureElement", "HTMLElement", &["picture"]),
    ("HTMLPreElement", "HTMLElement", &["pre", "listing", "xmp"]),
    ("HTMLProgressElement", "HTMLElement", &["progress"]),
    ("HTMLQuoteElement", "HTMLElement", &["q", "blockquote"]),
    ("HTMLScriptElement", "HTMLElement", &["script"]),
    ("HTMLSelectElement", "HTMLElement", &["select"]),
    ("HTMLSlotElement", "HTMLElement", &["slot"]),
    ("HTMLSourceElement", "HTMLElement", &["source"]),
    ("HTMLSpanElement", "HTMLElement", &["span"]),
    ("HTMLStyleElement", "HTMLElement", &["style"]),
    ("HTMLTableCaptionElement", "HTMLElement", &["caption"]),
    ("HTMLTableCellElement", "HTMLElement", &["td", "th"]),
    ("HTMLTableColElement", "HTMLElement", &["col", "colgroup"]),
    ("HTMLTableElement", "HTMLElement", &["table"]),
    ("HTMLTableRowElement", "HTMLElement", &["tr"]),
    (
        "HTMLTableSectionElement",
        "HTMLElement",
        &["tbody", "thead", "tfoot"],
    ),
    ("HTMLTemplateElement", "HTMLElement", &["template"]),
    ("HTMLTextAreaElement", "HTMLElement", &["textarea"]),
    ("HTMLTimeElement", "HTMLElement", &["time"]),
    ("HTMLTitleElement", "HTMLElement", &["title"]),
    ("HTMLTrackElement", "HTMLElement", &["track"]),
    ("HTMLUListElement", "HTMLElement", &["ul"]),
    ("HTMLUnknownElement", "HTMLElement", &[]),
];

/// Non-HTML interfaces below `Node`, `Element`, and `Document`:
/// `(interface, parent)`, parents first.
const OTHER_INTERFACES: &[(&str, &str)] = &[
    ("HTMLElement", "Element"),
    ("SVGElement", "Element"),
    ("SVGGraphicsElement", "SVGElement"),
    ("SVGSVGElement", "SVGGraphicsElement"),
    ("SVGGeometryElement", "SVGGraphicsElement"),
    ("SVGPathElement", "SVGGeometryElement"),
    ("CharacterData", "Node"),
    ("Text", "CharacterData"),
    ("Comment", "CharacterData"),
    ("DocumentFragment", "Node"),
    ("ShadowRoot", "DocumentFragment"),
    ("DocumentType", "Node"),
    ("HTMLDocument", "Document"),
];

/// The interface prototypes of one realm, by interface name.
#[derive(Clone, Default)]
pub(crate) struct DomInterfaces(Arc<HashMap<String, Object>>);

impl std::fmt::Debug for DomInterfaces {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "DomInterfaces({} interfaces)", self.0.len())
    }
}

impl DomInterfaces {
    /// The prototype of interface `name`, if it was registered.
    pub(crate) fn get(&self, name: &str) -> Option<Object> {
        self.0.get(name).cloned()
    }

    /// The prototype for an element named `local_name` in `namespace`.
    pub(crate) fn element(&self, local_name: &str, namespace: Namespace) -> Option<Object> {
        match namespace {
            Namespace::Html => {
                let interface = HTML_INTERFACES
                    .iter()
                    .find(|(_, _, tags)| tags.contains(&local_name))
                    .map_or("HTMLElement", |(name, _, _)| name);
                self.get(interface)
            }
            Namespace::Svg => self.get(match local_name {
                "svg" => "SVGSVGElement",
                "path" => "SVGPathElement",
                _ => "SVGGraphicsElement",
            }),
            Namespace::MathMl => None,
        }
    }
}

/// The prototype of the realm global interface `name`, if present.
fn existing(realm: &Realm, name: &str) -> Option<Object> {
    match realm.registered_global_value(name) {
        Some(Value::Function(constructor)) => match constructor.get_own_property("prototype") {
            Some(Value::Object(prototype)) => Some(prototype),
            _ => None,
        },
        _ => None,
    }
}

/// Registers (or reuses) the interfaces below `Node`, `Element`, and
/// `Document`, whose prototypes are given.
pub(crate) fn register(
    realm: &mut Realm,
    node: &Object,
    element: &Object,
    document: &Object,
) -> js::JsResult<DomInterfaces> {
    let mut prototypes: HashMap<String, Object> = HashMap::new();
    prototypes.insert("Node".into(), node.clone());
    prototypes.insert("Element".into(), element.clone());
    prototypes.insert("Document".into(), document.clone());
    let all = OTHER_INTERFACES.iter().copied().chain(
        HTML_INTERFACES
            .iter()
            .map(|(name, parent, _)| (*name, *parent)),
    );
    for (name, parent) in all {
        if let Some(prototype) = existing(realm, name) {
            prototypes.insert(name.into(), prototype);
            continue;
        }
        let parent = prototypes.get(parent).cloned();
        // `HTMLElement` is constructible so custom element classes can call
        // `super()`; the derived class then supplies the prototype.
        let construct: Option<js::HostFunction> = (name == "HTMLElement")
            .then(|| Arc::new(|_: &[Value]| Ok(Value::Object(Object::new()))) as js::HostFunction);
        let (constructor, prototype) = interfaces::define(name, parent.as_ref(), construct);
        interfaces::expose(realm, name, Value::Function(constructor))?;
        prototypes.insert(name.into(), prototype);
    }
    if let Some(html_element) = prototypes.get("HTMLElement") {
        interfaces::declare_methods(html_element, interfaces::DOM_METHODS);
    }
    for (name, methods) in TAG_METHODS {
        if let Some(prototype) = prototypes.get(*name) {
            interfaces::declare_methods(prototype, methods);
        }
    }
    Ok(DomInterfaces(Arc::new(prototypes)))
}

/// Methods specific to one element interface, declared up front.
const TAG_METHODS: &[(&str, &[&str])] = &[
    (
        "HTMLInputElement",
        &[
            "select",
            "setSelectionRange",
            "setRangeText",
            "checkValidity",
            "reportValidity",
            "setCustomValidity",
            "stepUp",
            "stepDown",
            "showPicker",
        ],
    ),
    (
        "HTMLTextAreaElement",
        &[
            "select",
            "setSelectionRange",
            "setRangeText",
            "checkValidity",
            "reportValidity",
            "setCustomValidity",
        ],
    ),
    (
        "HTMLFormElement",
        &[
            "submit",
            "requestSubmit",
            "reset",
            "checkValidity",
            "reportValidity",
        ],
    ),
    (
        "HTMLSelectElement",
        &[
            "add",
            "item",
            "namedItem",
            "checkValidity",
            "reportValidity",
            "setCustomValidity",
        ],
    ),
    (
        "HTMLButtonElement",
        &["checkValidity", "reportValidity", "setCustomValidity"],
    ),
];
