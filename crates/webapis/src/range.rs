//! The DOM `Range` interface: `document.createRange()` and `new Range()`.
//!
//! A range holds two boundary points (a node and an offset) in one
//! document. This module implements the boundary-point setters
//! (`setStart()`, `setEnd()`, `setStartBefore()`, `setStartAfter()`,
//! `setEndBefore()`, `setEndAfter()`, `selectNode()`,
//! `selectNodeContents()`, `collapse()`), the `startContainer`,
//! `startOffset`, `endContainer`, `endOffset`, `collapsed`, and
//! `commonAncestorContainer` getters, `cloneRange()`, `detach()`, and
//! `createContextualFragment()`, which parses markup into a
//! `DocumentFragment` (frameworks use it to turn sanitized HTML into nodes).
//!
//! Limitations:
//! - Ranges are not live: DOM mutations do not adjust their boundary points.
//! - Setting a start after the end (or an end before the start) does not
//!   collapse the range as the DOM Standard requires; offsets are clamped to
//!   the node's length instead of throwing `IndexSizeError`.
//! - `compareBoundaryPoints()`, `comparePoint()`, `isPointInRange()`,
//!   `deleteContents()`, `extractContents()`, `cloneContents()`,
//!   `insertNode()`, `surroundContents()`, `toString()`, and the geometry
//!   methods are not implemented.
//! - `createContextualFragment()` parses as if inside `<body>` whatever the
//!   context node is, and scripts in the fragment never run (see
//!   [`Document::parse_fragment`]).

use std::sync::{Arc, Mutex};

use html::{NodeID, NodeKind};
use js::{Function, JsResult, Object, Value};

use crate::document::Document;

type SharedDocument = Arc<Mutex<Document>>;

/// The `Range` comparison constants, on the constructor and on ranges.
const CONSTANTS: [(&str, f64); 4] = [
    ("START_TO_START", 0.0),
    ("START_TO_END", 1.0),
    ("END_TO_END", 2.0),
    ("END_TO_START", 3.0),
];

/// One range's boundary points.
#[derive(Clone, Copy)]
struct Boundaries {
    start: (NodeID, usize),
    end: (NodeID, usize),
}

/// The DOM "length" of `node`: the number of characters of a text or comment
/// node, otherwise its number of children.
fn node_length(document: &Document, node: NodeID) -> usize {
    let Some(data) = document
        .html_document()
        .and_then(|source| source.get_node(node))
    else {
        return 0;
    };
    match data.get_kind() {
        NodeKind::Text(text) | NodeKind::Comment(text) => text.encode_utf16().count(),
        _ => data.get_children().len(),
    }
}

/// `node`'s parent and its index among the parent's children, or `None`
/// for a node without a parent (the DOM throws `InvalidNodeTypeError`).
fn parent_and_index(document: &Document, node: NodeID) -> Option<(NodeID, usize)> {
    let source = document.html_document()?;
    let parent = source.get_node(node)?.get_parent()?;
    let index = source
        .get_node(parent)?
        .get_children()
        .iter()
        .position(|child| *child == node)?;
    Some((parent, index))
}

/// The nearest common inclusive ancestor of `a` and `b`.
fn common_ancestor(document: &Document, a: NodeID, b: NodeID) -> NodeID {
    let Some(source) = document.html_document() else {
        return a;
    };
    let ancestors = |mut node: NodeID| {
        let mut chain = vec![node];
        while let Some(parent) = source.get_node(node).and_then(|data| data.get_parent()) {
            chain.push(parent);
            node = parent;
        }
        chain
    };
    let of_b = ancestors(b);
    ancestors(a)
        .into_iter()
        .find(|node| of_b.contains(node))
        .unwrap_or(a)
}

fn invalid_node_type() -> js::JsError {
    crate::element::thrown_exception(
        "InvalidNodeTypeError",
        "The node has no parent, so no boundary point can be set relative to it",
    )
}

fn offset_argument(arguments: &[Value]) -> usize {
    match arguments.get(1) {
        Some(Value::Number(number)) if number.is_finite() && *number > 0.0 => {
            number.trunc() as usize
        }
        Some(Value::String(text)) => text.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

/// Builds a range of `document` collapsed at the start of the document, as
/// `document.createRange()` and `new Range()` do.
pub(crate) fn new_range(document: &SharedDocument) -> Value {
    let root = {
        let locked = document.lock().unwrap();
        locked
            .html_document()
            .map(|source| *source.get_root())
            .unwrap_or(NodeID::new(0))
    };
    range_object(
        document,
        Boundaries {
            start: (root, 0),
            end: (root, 0),
        },
    )
}

fn range_object(document: &SharedDocument, boundaries: Boundaries) -> Value {
    let range = Object::new();
    let state = Arc::new(Mutex::new(boundaries));
    for (name, value) in CONSTANTS {
        range.set_read_only(name, Value::Number(value));
    }

    let point_getter = |start: bool, node: bool| {
        let document = Arc::clone(document);
        let state = Arc::clone(&state);
        Arc::new(move || {
            let boundaries = *state.lock().unwrap();
            let (container, offset) = if start {
                boundaries.start
            } else {
                boundaries.end
            };
            if node {
                crate::node::wrap(&document, container)
            } else {
                Ok(Value::Number(offset as f64))
            }
        }) as js::HostGetter
    };
    range.define_accessor("startContainer", point_getter(true, true), None);
    range.define_accessor("startOffset", point_getter(true, false), None);
    range.define_accessor("endContainer", point_getter(false, true), None);
    range.define_accessor("endOffset", point_getter(false, false), None);
    {
        let state = Arc::clone(&state);
        range.define_accessor(
            "collapsed",
            Arc::new(move || {
                let boundaries = *state.lock().unwrap();
                Ok(Value::Boolean(boundaries.start == boundaries.end))
            }),
            None,
        );
    }
    {
        let document = Arc::clone(document);
        let state = Arc::clone(&state);
        range.define_accessor(
            "commonAncestorContainer",
            Arc::new(move || {
                let boundaries = *state.lock().unwrap();
                let ancestor = common_ancestor(
                    &document.lock().unwrap(),
                    boundaries.start.0,
                    boundaries.end.0,
                );
                crate::node::wrap(&document, ancestor)
            }),
            None,
        );
    }

    // setStart(node, offset) / setEnd(node, offset).
    for (name, start) in [("setStart", true), ("setEnd", false)] {
        let state = Arc::clone(&state);
        range.set_method(
            name,
            Arc::new(move |arguments| {
                let (document, node) =
                    crate::node::node_of(arguments.first().unwrap_or(&Value::Undefined))?;
                let length = node_length(&document.lock().unwrap(), node);
                let point = (node, offset_argument(arguments).min(length));
                let mut boundaries = state.lock().unwrap();
                if start {
                    boundaries.start = point;
                } else {
                    boundaries.end = point;
                }
                Ok(Value::Undefined)
            }),
        );
    }

    // set{Start,End}{Before,After}(node).
    for (name, start, after) in [
        ("setStartBefore", true, false),
        ("setStartAfter", true, true),
        ("setEndBefore", false, false),
        ("setEndAfter", false, true),
    ] {
        let state = Arc::clone(&state);
        range.set_method(
            name,
            Arc::new(move |arguments| {
                let (document, node) =
                    crate::node::node_of(arguments.first().unwrap_or(&Value::Undefined))?;
                let (parent, index) = parent_and_index(&document.lock().unwrap(), node)
                    .ok_or_else(invalid_node_type)?;
                let point = (parent, index + usize::from(after));
                let mut boundaries = state.lock().unwrap();
                if start {
                    boundaries.start = point;
                } else {
                    boundaries.end = point;
                }
                Ok(Value::Undefined)
            }),
        );
    }

    {
        let state = Arc::clone(&state);
        range.set_method(
            "selectNode",
            Arc::new(move |arguments| {
                let (document, node) =
                    crate::node::node_of(arguments.first().unwrap_or(&Value::Undefined))?;
                let (parent, index) = parent_and_index(&document.lock().unwrap(), node)
                    .ok_or_else(invalid_node_type)?;
                *state.lock().unwrap() = Boundaries {
                    start: (parent, index),
                    end: (parent, index + 1),
                };
                Ok(Value::Undefined)
            }),
        );
    }
    {
        let state = Arc::clone(&state);
        range.set_method(
            "selectNodeContents",
            Arc::new(move |arguments| {
                let (document, node) =
                    crate::node::node_of(arguments.first().unwrap_or(&Value::Undefined))?;
                let length = node_length(&document.lock().unwrap(), node);
                *state.lock().unwrap() = Boundaries {
                    start: (node, 0),
                    end: (node, length),
                };
                Ok(Value::Undefined)
            }),
        );
    }
    {
        let state = Arc::clone(&state);
        range.set_method(
            "collapse",
            Arc::new(move |arguments| {
                let to_start = arguments.first().is_some_and(crate::interfaces::truthy);
                let mut boundaries = state.lock().unwrap();
                if to_start {
                    boundaries.end = boundaries.start;
                } else {
                    boundaries.start = boundaries.end;
                }
                Ok(Value::Undefined)
            }),
        );
    }
    {
        let document = Arc::clone(document);
        let state = Arc::clone(&state);
        range.set_method(
            "cloneRange",
            Arc::new(move |_| Ok(range_object(&document, *state.lock().unwrap()))),
        );
    }
    range.set_method("detach", Arc::new(|_| Ok(Value::Undefined)));
    {
        let document = Arc::clone(document);
        range.set_method(
            "createContextualFragment",
            Arc::new(move |arguments| {
                let markup = arguments.first().map(Value::to_string).unwrap_or_default();
                let fragment = document.lock().unwrap().parse_fragment(&markup);
                crate::node::wrap(&document, fragment)
            }),
        );
    }
    Value::Object(range)
}

/// Installs `document.createRange()` on `document_object` and exposes the
/// `Range` constructor (with its comparison constants) as a global.
pub(crate) fn install(
    realm: &mut js::Realm,
    document_object: &Object,
    document: &SharedDocument,
) -> JsResult<()> {
    let create_document = Arc::clone(document);
    document_object.set_method(
        "createRange",
        Arc::new(move |_| Ok(new_range(&create_document))),
    );
    let construct_document = Arc::clone(document);
    let construct: js::HostFunction = Arc::new(move |_| Ok(new_range(&construct_document)));
    let constructor = Function::from_host_constructor("Range", Arc::clone(&construct), construct);
    for (name, value) in CONSTANTS {
        constructor.set_read_only_property(name, Value::Number(value));
    }
    crate::interfaces::expose(realm, "Range", Value::Function(constructor))
}
