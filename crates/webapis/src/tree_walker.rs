//! `document.createTreeWalker()`, the `NodeFilter` constants, and
//! `XMLSerializer`.
//!
//! The tree walker follows the DOM Standard's traversal algorithms
//! (`parentNode()`, `firstChild()`, `lastChild()`, `previousSibling()`,
//! `nextSibling()`, `previousNode()`, `nextNode()`) over the document arena.
//! Its filter may be a function or an object with `acceptNode()`; it is
//! called without holding the document lock, so it can read the DOM.
//! `currentNode` can be read and assigned.
//!
//! `XMLSerializer.serializeToString(node)` serializes elements as
//! `outerHTML`, documents and fragments as their children's markup, and
//! text as escaped character data.
//!
//! Limitations: an exception thrown by the filter propagates, but the
//! walker's "active" flag (which makes re-entrant traversal throw
//! `InvalidStateError`) is not modeled. `XMLSerializer` uses the HTML
//! serialization rules, not XML ones: it adds no `xmlns` attribute and
//! writes void elements as `<br>`, which HTML parsers read back the same
//! way. `createNodeIterator()` is not implemented.

use std::sync::{Arc, Mutex};

use html::{NodeID, NodeKind};
use js::{Function, JsError, JsResult, Object, Value};

use crate::document::Document;

type SharedDocument = Arc<Mutex<Document>>;

const FILTER_ACCEPT: u8 = 1;
const FILTER_REJECT: u8 = 2;
const FILTER_SKIP: u8 = 3;

/// The `NodeFilter` constants exposed on the global `NodeFilter` object.
const NODE_FILTER: &[(&str, f64)] = &[
    ("FILTER_ACCEPT", 1.0),
    ("FILTER_REJECT", 2.0),
    ("FILTER_SKIP", 3.0),
    ("SHOW_ALL", 4_294_967_295.0),
    ("SHOW_ELEMENT", 0x1 as f64),
    ("SHOW_ATTRIBUTE", 0x2 as f64),
    ("SHOW_TEXT", 0x4 as f64),
    ("SHOW_CDATA_SECTION", 0x8 as f64),
    ("SHOW_PROCESSING_INSTRUCTION", 0x40 as f64),
    ("SHOW_COMMENT", 0x80 as f64),
    ("SHOW_DOCUMENT", 0x100 as f64),
    ("SHOW_DOCUMENT_TYPE", 0x200 as f64),
    ("SHOW_DOCUMENT_FRAGMENT", 0x400 as f64),
];

/// The tree a walker traverses and its configuration.
struct Walker {
    document: SharedDocument,
    root: NodeID,
    what_to_show: u32,
    filter: Value,
    current: Mutex<NodeID>,
}

/// The DOM `nodeType` of an arena node.
fn node_type(kind: &NodeKind) -> u32 {
    match kind {
        NodeKind::Element(_) => 1,
        NodeKind::Text(_) => 3,
        NodeKind::Comment(_) => 8,
        NodeKind::Document => 9,
        NodeKind::Doctype(_) => 10,
        NodeKind::DocumentFragment => 11,
        NodeKind::None => 0,
    }
}

impl Walker {
    fn read<T>(&self, read: impl FnOnce(&html::HTMLDocument) -> Option<T>) -> Option<T> {
        let document = self.document.lock().unwrap();
        read(document.html_document()?)
    }

    fn parent(&self, node: NodeID) -> Option<NodeID> {
        self.read(|source| source.get_node(node)?.get_parent())
    }

    fn first_child(&self, node: NodeID) -> Option<NodeID> {
        self.read(|source| source.get_node(node)?.get_children().first().copied())
    }

    fn last_child(&self, node: NodeID) -> Option<NodeID> {
        self.read(|source| source.get_node(node)?.get_children().last().copied())
    }

    fn sibling(&self, node: NodeID, next: bool) -> Option<NodeID> {
        self.read(|source| {
            let parent = source.get_node(node)?.get_parent()?;
            let siblings = source.get_node(parent)?.get_children();
            let index = siblings.iter().position(|child| *child == node)?;
            if next {
                siblings.get(index + 1).copied()
            } else {
                index
                    .checked_sub(1)
                    .and_then(|index| siblings.get(index).copied())
            }
        })
    }

    /// The DOM "filter" algorithm: `whatToShow`, then the filter callback.
    fn filter(&self, node: NodeID) -> JsResult<u8> {
        let kind = self
            .read(|source| Some(node_type(source.get_node(node)?.get_kind())))
            .unwrap_or(0);
        if kind == 0 || self.what_to_show & (1 << (kind - 1)) == 0 {
            return Ok(FILTER_SKIP);
        }
        let (callback, this) = match &self.filter {
            Value::Function(function) => (function.clone(), Value::Undefined),
            Value::Object(object) => match object.get("acceptNode") {
                Some(Value::Function(function)) => (function, Value::Object(object.clone())),
                _ => {
                    return Err(crate::element::thrown_exception(
                        "TypeError",
                        "NodeFilter has no acceptNode() method",
                    ));
                }
            },
            _ => return Ok(FILTER_ACCEPT),
        };
        let wrapper = crate::node::wrap(&self.document, node)?;
        let evaluator = self.document.lock().unwrap().event_evaluator.clone();
        let result = match evaluator {
            Some(evaluator) => evaluator.call_with_this_reentrant(&callback, this, &[wrapper])?,
            None => callback.call_with_this(this, &[wrapper])?,
        };
        Ok(match result {
            Value::Number(2.0) => FILTER_REJECT,
            Value::Number(3.0) => FILTER_SKIP,
            // FILTER_ACCEPT, and any other value: anything that is not
            // REJECT or SKIP behaves as ACCEPT in traversal.
            _ => FILTER_ACCEPT,
        })
    }

    fn current(&self) -> NodeID {
        *self.current.lock().unwrap()
    }

    fn accept(&self, node: NodeID) -> JsResult<Value> {
        *self.current.lock().unwrap() = node;
        crate::node::wrap(&self.document, node)
    }

    fn parent_node(&self) -> JsResult<Value> {
        let mut node = Some(self.current());
        while let Some(current) = node {
            if current == self.root {
                break;
            }
            node = self.parent(current);
            if let Some(parent) = node
                && self.filter(parent)? == FILTER_ACCEPT
            {
                return self.accept(parent);
            }
        }
        Ok(Value::Null)
    }

    /// The DOM "traverse children" algorithm.
    fn traverse_children(&self, first: bool) -> JsResult<Value> {
        let current = self.current();
        let child = |node| {
            if first {
                self.first_child(node)
            } else {
                self.last_child(node)
            }
        };
        let mut node = child(current);
        while let Some(candidate) = node {
            let result = self.filter(candidate)?;
            if result == FILTER_ACCEPT {
                return self.accept(candidate);
            }
            if result == FILTER_SKIP
                && let Some(grandchild) = child(candidate)
            {
                node = Some(grandchild);
                continue;
            }
            let mut walk = Some(candidate);
            node = None;
            while let Some(at) = walk {
                if let Some(sibling) = self.sibling(at, first) {
                    node = Some(sibling);
                    break;
                }
                let parent = self.parent(at);
                if parent.is_none() || parent == Some(self.root) || parent == Some(current) {
                    return Ok(Value::Null);
                }
                walk = parent;
            }
        }
        Ok(Value::Null)
    }

    /// The DOM "traverse siblings" algorithm.
    fn traverse_siblings(&self, next: bool) -> JsResult<Value> {
        let mut node = self.current();
        if node == self.root {
            return Ok(Value::Null);
        }
        loop {
            let mut sibling = self.sibling(node, next);
            while let Some(candidate) = sibling {
                node = candidate;
                let result = self.filter(node)?;
                if result == FILTER_ACCEPT {
                    return self.accept(node);
                }
                sibling = if next {
                    self.first_child(node)
                } else {
                    self.last_child(node)
                };
                if result == FILTER_REJECT || sibling.is_none() {
                    sibling = self.sibling(node, next);
                }
            }
            match self.parent(node) {
                None => return Ok(Value::Null),
                Some(parent) if parent == self.root => return Ok(Value::Null),
                Some(parent) => {
                    node = parent;
                    if self.filter(node)? == FILTER_ACCEPT {
                        return Ok(Value::Null);
                    }
                }
            }
        }
    }

    fn next_node(&self) -> JsResult<Value> {
        let mut node = self.current();
        let mut result = FILTER_ACCEPT;
        loop {
            while result != FILTER_REJECT {
                let Some(child) = self.first_child(node) else {
                    break;
                };
                node = child;
                result = self.filter(node)?;
                if result == FILTER_ACCEPT {
                    return self.accept(node);
                }
            }
            let mut temporary = Some(node);
            let mut following = None;
            while let Some(at) = temporary {
                if at == self.root {
                    return Ok(Value::Null);
                }
                if let Some(sibling) = self.sibling(at, true) {
                    following = Some(sibling);
                    break;
                }
                temporary = self.parent(at);
            }
            let Some(sibling) = following else {
                return Ok(Value::Null);
            };
            node = sibling;
            result = self.filter(node)?;
            if result == FILTER_ACCEPT {
                return self.accept(node);
            }
        }
    }

    fn previous_node(&self) -> JsResult<Value> {
        let mut node = self.current();
        while node != self.root {
            let mut sibling = self.sibling(node, false);
            while let Some(candidate) = sibling {
                node = candidate;
                let mut result = self.filter(node)?;
                while result != FILTER_REJECT {
                    let Some(child) = self.last_child(node) else {
                        break;
                    };
                    node = child;
                    result = self.filter(node)?;
                }
                if result == FILTER_ACCEPT {
                    return self.accept(node);
                }
                sibling = self.sibling(node, false);
            }
            let Some(parent) = self.parent(node) else {
                return Ok(Value::Null);
            };
            if node == self.root {
                return Ok(Value::Null);
            }
            node = parent;
            if self.filter(node)? == FILTER_ACCEPT {
                return self.accept(node);
            }
        }
        Ok(Value::Null)
    }
}

/// Converts `whatToShow` as WebIDL `unsigned long` does; absent means
/// `SHOW_ALL`.
fn what_to_show(value: Option<&Value>) -> u32 {
    match value {
        None | Some(Value::Undefined) => u32::MAX,
        Some(Value::Number(number)) if number.is_finite() => {
            (number.trunc().rem_euclid(4_294_967_296.0)) as u32
        }
        Some(_) => 0,
    }
}

/// Implements `document.createTreeWalker(root, whatToShow, filter)`.
fn create_tree_walker(arguments: &[Value]) -> JsResult<Value> {
    let (document, root) = crate::node::node_of(arguments.first().unwrap_or(&Value::Undefined))?;
    let filter = match arguments.get(2) {
        None | Some(Value::Undefined | Value::Null) => Value::Null,
        Some(filter @ (Value::Function(_) | Value::Object(_))) => filter.clone(),
        Some(_) => {
            return Err(crate::element::thrown_exception(
                "TypeError",
                "TreeWalker filter must be a function or a NodeFilter object",
            ));
        }
    };
    let walker = Arc::new(Walker {
        document,
        root,
        what_to_show: what_to_show(arguments.get(1)),
        filter: filter.clone(),
        current: Mutex::new(root),
    });
    let object = Object::new();
    object.set_read_only("root", arguments[0].clone());
    object.set_read_only("whatToShow", Value::Number(f64::from(walker.what_to_show)));
    object.set_read_only("filter", filter);
    {
        let getter = Arc::clone(&walker);
        let setter = Arc::clone(&walker);
        object.define_accessor(
            "currentNode",
            Arc::new(move || crate::node::wrap(&getter.document, getter.current())),
            Some(Arc::new(move |value| {
                let (_, node) = crate::node::node_of(&value)?;
                *setter.current.lock().unwrap() = node;
                Ok(())
            })),
        );
    }
    type Step = fn(&Walker) -> JsResult<Value>;
    let steps: [(&str, Step); 7] = [
        ("parentNode", Walker::parent_node),
        ("firstChild", |walker| walker.traverse_children(true)),
        ("lastChild", |walker| walker.traverse_children(false)),
        ("nextSibling", |walker| walker.traverse_siblings(true)),
        ("previousSibling", |walker| walker.traverse_siblings(false)),
        ("nextNode", Walker::next_node),
        ("previousNode", Walker::previous_node),
    ];
    for (name, step) in steps {
        let walker = Arc::clone(&walker);
        object.set_method(name, Arc::new(move |_| step(&walker)));
    }
    Ok(Value::Object(object))
}

/// Escapes text for HTML serialization.
fn escape_text(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\u{a0}', "&nbsp;")
}

/// Implements `XMLSerializer.prototype.serializeToString(node)`.
fn serialize_to_string(arguments: &[Value]) -> JsResult<Value> {
    let (document, node) = crate::node::node_of(arguments.first().unwrap_or(&Value::Undefined))?;
    let document = document.lock().unwrap();
    let source = document
        .html_document()
        .ok_or_else(|| JsError::new("InvalidStateError: the node has no document"))?;
    let markup = match source.get_node(node).map(|data| data.get_kind()) {
        Some(NodeKind::Element(_) | NodeKind::Doctype(_) | NodeKind::Comment(_)) => {
            source.outer_html(node).unwrap_or_default()
        }
        Some(NodeKind::Text(text)) => escape_text(text),
        Some(NodeKind::Document | NodeKind::DocumentFragment) => {
            source.node_inner_html(node).unwrap_or_default()
        }
        Some(NodeKind::None) | None => String::new(),
    };
    Ok(Value::String(markup))
}

/// Installs `document.createTreeWalker()` on `document_object`.
pub(crate) fn install_document(document_object: &Object) {
    document_object.set_method("createTreeWalker", Arc::new(create_tree_walker));
}

/// Exposes the `NodeFilter` constants and the `XMLSerializer` constructor
/// as globals.
pub(crate) fn register(realm: &mut js::Realm) -> JsResult<()> {
    let node_filter = Object::new();
    for (name, value) in NODE_FILTER {
        node_filter.set_read_only(*name, Value::Number(*value));
    }
    crate::interfaces::expose(realm, "NodeFilter", Value::Object(node_filter))?;
    let construct: js::HostFunction = Arc::new(|_| {
        let serializer = Object::new();
        serializer.set_method("serializeToString", Arc::new(serialize_to_string));
        Ok(Value::Object(serializer))
    });
    let constructor =
        Function::from_host_constructor("XMLSerializer", Arc::clone(&construct), construct);
    crate::interfaces::expose(realm, "XMLSerializer", Value::Function(constructor))
}
