//! `HTMLSelectElement.options` for script element wrappers.
//!
//! The returned object is a same-object, live `HTMLOptionsCollection`-like
//! view. Its indexed and named properties read the select's current list of
//! options in tree order. The runtime exposes the collection as a host object
//! rather than as a full `HTMLOptionsCollection` interface object; the
//! supported collection methods still use the shared DOM mutation boundary.

use std::sync::{Arc, Mutex};

use html::{Namespace, NodeID, NodeKind};
use js::{JsResult, Object, Value};

use crate::document::Document;
use crate::element::{Element, mutate_tree, node_argument, wrap_element};
use crate::node_tree::NodeInput;

/// Installs the read-only, live `options` collection on `<select>` wrappers.
pub(super) fn install(object: &Object, element: &Element, document: &Arc<Mutex<Document>>) {
    if element.local_name == "select" && element.namespace == Namespace::Html {
        object.set_read_only(
            "options",
            Value::Object(options_collection(element.node, document)),
        );
    }
}

/// Builds the live collection view for the list of options rooted at `select`.
fn options_collection(select: NodeID, document: &Arc<Mutex<Document>>) -> Object {
    let collection = Object::new();

    let length_document = document.clone();
    collection.define_accessor(
        "length",
        Arc::new(move || {
            Ok(Value::Number(
                option_nodes(&length_document, select).len() as f64
            ))
        }),
        {
            let length_document = document.clone();
            Some(Arc::new(move |value| {
                set_length(&length_document, select, unsigned_long(&value))
            }))
        },
    );

    let item_document = document.clone();
    collection.set_method(
        "item",
        Arc::new(move |arguments: &[Value]| {
            let index = unsigned_long(arguments.first().unwrap_or(&Value::Undefined));
            option_at(&item_document, select, index)
        }),
    );

    let named_document = document.clone();
    collection.set_method(
        "namedItem",
        Arc::new(move |arguments: &[Value]| {
            let name = arguments
                .first()
                .map_or_else(|| "undefined".to_owned(), ToString::to_string);
            match named_option(&named_document, select, &name) {
                Some(node) => wrap_element(&named_document, node),
                None => Ok(Value::Null),
            }
        }),
    );

    let add_document = document.clone();
    collection.set_method(
        "add",
        Arc::new(move |arguments: &[Value]| {
            let Some(element) = arguments.first() else {
                return Err(js::JsError::new("TypeError: missing option element"));
            };
            add_option(&add_document, select, element, arguments.get(1))
        }),
    );

    let remove_document = document.clone();
    collection.set_method(
        "remove",
        Arc::new(move |arguments: &[Value]| {
            let index = signed_long(arguments.first().unwrap_or(&Value::Undefined));
            remove_option(&remove_document, select, index)
        }),
    );

    let selected_index_document = document.clone();
    collection.define_accessor(
        "selectedIndex",
        Arc::new(move || {
            Ok(Value::Number(
                selected_index(&selected_index_document, select) as f64,
            ))
        }),
        {
            let selected_index_document = document.clone();
            Some(Arc::new(move |value| {
                set_selected_index(&selected_index_document, select, signed_long(&value))
            }))
        },
    );

    let get_document = document.clone();
    let keys_document = document.clone();
    collection.set_property_hooks(
        Arc::new(move |property| {
            if let Some(index) = array_index(property) {
                let Some(&node) = option_nodes(&get_document, select).get(index) else {
                    return Ok(None);
                };
                return wrap_element(&get_document, node).map(Some);
            }
            match named_option(&get_document, select, property) {
                Some(node) => wrap_element(&get_document, node).map(Some),
                None => Ok(None),
            }
        }),
        {
            let setter_document = document.clone();
            Arc::new(move |property, value| {
                let Some(index) = array_index(property) else {
                    return Ok(false);
                };
                set_indexed(&setter_document, select, index, value)?;
                Ok(true)
            })
        },
        Arc::new(move || {
            let nodes = option_nodes(&keys_document, select);
            let mut keys: Vec<String> = (0..nodes.len()).map(|index| index.to_string()).collect();
            for name in supported_names(&keys_document, &nodes) {
                if !keys.contains(&name) {
                    keys.push(name);
                }
            }
            Ok(keys)
        }),
    );

    collection
}

/// Returns the select element's list of options, in tree order.
fn option_nodes(document: &Arc<Mutex<Document>>, select: NodeID) -> Vec<NodeID> {
    let document = document.lock().unwrap();
    let Some(source) = document.html_document() else {
        return Vec::new();
    };
    let mut options = Vec::new();
    collect_options(source, select, &mut options);
    options
}

fn collect_options(source: &html::HTMLDocument, node: NodeID, options: &mut Vec<NodeID>) {
    let Some(entry) = source.get_node(node) else {
        return;
    };
    for &child in entry.get_children() {
        let Some(child_entry) = source.get_node(child) else {
            continue;
        };
        let NodeKind::Element(element) = child_entry.get_kind() else {
            continue;
        };
        if element.get_namespace() != &Namespace::Html {
            continue;
        }
        if element.get_name() == "option" {
            options.push(child);
            continue;
        }
        if matches!(
            element.get_name().as_str(),
            "select" | "hr" | "datalist" | "selectedcontent"
        ) || (element.get_name() == "optgroup" && has_optgroup_ancestor(source, node))
        {
            continue;
        }
        collect_options(source, child, options);
    }
}

fn has_optgroup_ancestor(source: &html::HTMLDocument, mut node: NodeID) -> bool {
    while let Some(parent) = source.get_node(node).and_then(|entry| entry.get_parent()) {
        node = parent;
        if matches!(source.get_node(node).map(|entry| entry.get_kind()), Some(NodeKind::Element(element)) if element.get_namespace() == &Namespace::Html && element.get_name() == "optgroup")
        {
            return true;
        }
    }
    false
}

fn option_at(document: &Arc<Mutex<Document>>, select: NodeID, index: usize) -> JsResult<Value> {
    match option_nodes(document, select).get(index) {
        Some(&node) => wrap_element(document, node),
        None => Ok(Value::Null),
    }
}

fn named_option(document: &Arc<Mutex<Document>>, select: NodeID, name: &str) -> Option<NodeID> {
    if name.is_empty() {
        return None;
    }
    let document = document.lock().unwrap();
    let source = document.html_document()?;
    option_nodes_from_source(source, select)
        .into_iter()
        .find(|node| {
            let Some(NodeKind::Element(element)) =
                source.get_node(*node).map(|entry| entry.get_kind())
            else {
                return false;
            };
            element.get_attributes().iter().any(|attribute| {
                (attribute.get_name() == "id" || attribute.get_name() == "name")
                    && attribute.get_value() == name
            })
        })
}

fn supported_names(document: &Arc<Mutex<Document>>, nodes: &[NodeID]) -> Vec<String> {
    let document = document.lock().unwrap();
    let Some(source) = document.html_document() else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for node in nodes {
        let Some(NodeKind::Element(element)) = source.get_node(*node).map(|entry| entry.get_kind())
        else {
            continue;
        };
        for attribute_name in ["id", "name"] {
            let Some(value) = element
                .get_attributes()
                .iter()
                .find(|attribute| attribute.get_name() == attribute_name)
                .map(|attribute| attribute.get_value())
            else {
                continue;
            };
            if !value.is_empty() && !names.iter().any(|name| name == value) {
                names.push(value.clone());
            }
        }
    }
    names
}

fn option_nodes_from_source(source: &html::HTMLDocument, select: NodeID) -> Vec<NodeID> {
    let mut options = Vec::new();
    collect_options(source, select, &mut options);
    options
}

fn option_at_node(source: &html::HTMLDocument, select: NodeID, index: usize) -> Option<NodeID> {
    option_nodes_from_source(source, select).get(index).copied()
}

fn is_option_or_optgroup(document: &Document, node: NodeID) -> bool {
    document.html_document().and_then(|source| source.get_node(node)).is_some_and(
        |entry| matches!(entry.get_kind(), NodeKind::Element(element) if element.get_namespace() == &Namespace::Html && matches!(element.get_name().as_str(), "option" | "optgroup")),
    )
}

fn contains_node(source: &html::HTMLDocument, ancestor: NodeID, mut node: NodeID) -> bool {
    loop {
        if node == ancestor {
            return true;
        }
        let Some(parent) = source.get_node(node).and_then(|entry| entry.get_parent()) else {
            return false;
        };
        node = parent;
    }
}

fn add_option(
    document: &Arc<Mutex<Document>>,
    select: NodeID,
    element: &Value,
    before: Option<&Value>,
) -> JsResult<Value> {
    let (element_node, element_object) = node_argument(element)
        .ok_or_else(|| js::JsError::new("TypeError: expected an option or optgroup element"))?;
    let (reference, parent) = {
        let document = document.lock().unwrap();
        if !is_option_or_optgroup(&document, element_node) {
            return Err(js::JsError::new(
                "TypeError: expected an option or optgroup element",
            ));
        }
        let source = document
            .html_document()
            .ok_or_else(|| js::JsError::new("NotFoundError: select is not in a document"))?;
        if source.get_node(select).is_none() || contains_node(source, element_node, select) {
            return Err(js::JsError::new(
                "HierarchyRequestError: invalid option hierarchy",
            ));
        }
        let reference = match before {
            None | Some(Value::Null | Value::Undefined) => None,
            Some(Value::Number(number)) => {
                option_at_node(source, select, unsigned_long(&Value::Number(*number)))
            }
            Some(value) => {
                let (node, _) = node_argument(value)
                    .ok_or_else(|| js::JsError::new("TypeError: invalid before argument"))?;
                if !contains_node(source, select, node) {
                    return Err(js::JsError::new(
                        "NotFoundError: before is not a select descendant",
                    ));
                }
                Some(node)
            }
        };
        if reference == Some(element_node) {
            return Ok(Value::Undefined);
        }
        let parent = reference
            .and_then(|node| source.get_node(node).and_then(|entry| entry.get_parent()))
            .unwrap_or(select);
        (reference, parent)
    };
    mutate_tree(document, &[element_object], &[], |document| {
        if let Some(reference) = reference {
            document.before(reference, &[NodeInput::Node(element_node)])?;
        } else {
            document.append(parent, &[NodeInput::Node(element_node)])?;
        }
        Ok(())
    })?;
    Ok(Value::Undefined)
}

fn remove_option(document: &Arc<Mutex<Document>>, select: NodeID, index: isize) -> JsResult<Value> {
    if index < 0 {
        return Ok(Value::Undefined);
    }
    let (node, parent, object) = {
        let document_state = document.lock().unwrap();
        let source = document_state
            .html_document()
            .ok_or_else(|| js::JsError::new("NotFoundError: select is not in a document"))?;
        let Some(node) = option_at_node(source, select, index as usize) else {
            return Ok(Value::Undefined);
        };
        let parent = source
            .get_node(node)
            .and_then(|entry| entry.get_parent())
            .ok_or_else(|| js::JsError::new("NotFoundError: option is detached"))?;
        let object = match wrap_element(document, node)? {
            Value::Object(object) => object,
            _ => return Ok(Value::Undefined),
        };
        (node, parent, object)
    };
    mutate_tree(document, &[], &[object], |document| {
        document.remove_child(parent, node)?;
        Ok(())
    })?;
    Ok(Value::Undefined)
}

fn set_length(document: &Arc<Mutex<Document>>, select: NodeID, length: usize) -> JsResult<()> {
    let current = option_nodes(document, select);
    if length > current.len() {
        if length > 100_000 {
            return Ok(());
        }
        let count = length - current.len();
        let mut new_nodes = Vec::with_capacity(count);
        let mut document_state = document.lock().unwrap();
        for _ in 0..count {
            new_nodes.push(document_state.create_element("option")?.node);
        }
        document_state
            .append(
                select,
                &new_nodes
                    .into_iter()
                    .map(NodeInput::Node)
                    .collect::<Vec<_>>(),
            )
            .map_err(|error| js::JsError::new(error.to_string()))?;
        return Ok(());
    }
    let removed = current[length..]
        .iter()
        .filter_map(|node| wrap_element(document, *node).ok())
        .filter_map(|value| match value {
            Value::Object(object) => Some(object),
            _ => None,
        })
        .collect::<Vec<_>>();
    mutate_tree(document, &[], &removed, |document| {
        for node in current[length..].iter().rev() {
            let Some(parent) = document
                .html_document()
                .and_then(|source| source.get_node(*node))
                .and_then(|entry| entry.get_parent())
            else {
                continue;
            };
            document.remove_child(parent, *node)?;
        }
        Ok(())
    })
}

fn set_indexed(
    document: &Arc<Mutex<Document>>,
    select: NodeID,
    index: usize,
    value: Value,
) -> JsResult<()> {
    if matches!(value, Value::Null) {
        return remove_option(document, select, index as isize).map(|_| ());
    }
    let (new_node, new_object) = node_argument(&value)
        .ok_or_else(|| js::JsError::new("TypeError: indexed option value must be an option"))?;
    let (current, parent, old_node) = {
        let document_state = document.lock().unwrap();
        if !is_option_or_optgroup(&document_state, new_node)
            || !document_state.html_document().is_some_and(|source| {
                matches!(source.get_node(new_node).map(|entry| entry.get_kind()), Some(NodeKind::Element(element)) if element.get_name() == "option")
            })
        {
            return Err(js::JsError::new("TypeError: indexed option value must be an option"));
        }
        let source = document_state
            .html_document()
            .ok_or_else(|| js::JsError::new("NotFoundError: select is not in a document"))?;
        let current = option_nodes_from_source(source, select);
        let old = current.get(index).copied();
        let parent = old.and_then(|node| {
            document_state
                .html_document()
                .and_then(|source| source.get_node(node))
                .and_then(|entry| entry.get_parent())
        });
        (current, parent, old)
    };
    let old_object = old_node.and_then(|node| match wrap_element(document, node).ok() {
        Some(Value::Object(object)) => Some(object),
        _ => None,
    });
    let removed = old_object
        .as_ref()
        .map_or_else(Vec::new, |object| vec![object.clone()]);
    mutate_tree(document, &[new_object], &removed, |document| {
        if index < current.len() {
            document.replace_child(
                parent.expect("option has a parent"),
                new_node,
                current[index],
            )?;
        } else {
            let count = index - current.len();
            let mut nodes = Vec::with_capacity(count + 1);
            for _ in 0..count {
                let node = document
                    .create_element("option")
                    .map_err(|_| crate::DomException::HierarchyRequestError)?
                    .node;
                nodes.push(NodeInput::Node(node));
            }
            nodes.push(NodeInput::Node(new_node));
            document.append(select, &nodes)?;
        }
        Ok(())
    })
}

fn selected_index(document: &Arc<Mutex<Document>>, select: NodeID) -> isize {
    let document = document.lock().unwrap();
    let Some(source) = document.html_document() else {
        return -1;
    };
    option_nodes_from_source(source, select)
        .iter()
        .position(|node| {
            source
                .get_node(*node)
                .is_some_and(|entry| has_attribute(entry, "selected"))
        })
        .map_or(-1, |index| index as isize)
}

fn set_selected_index(
    document: &Arc<Mutex<Document>>,
    select: NodeID,
    index: isize,
) -> JsResult<()> {
    let nodes = option_nodes(document, select);
    let mut document = document.lock().unwrap();
    for node in &nodes {
        document.remove_attribute(*node, "selected")?;
    }
    if index >= 0 {
        if let Some(node) = nodes.get(index as usize) {
            document.set_attribute(*node, "selected", "")?;
        }
    }
    Ok(())
}

fn has_attribute(node: &html::Node, name: &str) -> bool {
    matches!(node.get_kind(), NodeKind::Element(element) if element.get_attributes().iter().any(|attribute| attribute.get_name() == name))
}

fn array_index(property: &str) -> Option<usize> {
    if property.is_empty() || (property.len() > 1 && property.starts_with('0')) {
        return None;
    }
    if !property.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    property.parse().ok()
}

fn unsigned_long(value: &Value) -> usize {
    let number = match value {
        Value::Number(number) => *number,
        Value::Boolean(flag) => f64::from(u8::from(*flag)),
        Value::String(text) => text.trim().parse().unwrap_or(f64::NAN),
        Value::Null => 0.0,
        _ => f64::NAN,
    };
    if !number.is_finite() {
        return 0;
    }
    number.trunc().rem_euclid(4_294_967_296.0) as usize
}

fn signed_long(value: &Value) -> isize {
    let unsigned = unsigned_long(value) as u32;
    i32::from_ne_bytes(unsigned.to_ne_bytes()) as isize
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
    fn options_traverse_nested_option_groups_in_tree_order() {
        let mut realm = realm_with(
            "<select id='s'><option id='one'></option><optgroup><option id='two'></option></optgroup><option id='three'></option></select>",
        );
        assert_eq!(
            eval(
                &mut realm,
                "var o = document.getElementById('s').options; o.length + ':' + o[0].getAttribute('id') + ':' + o.item(1).getAttribute('id') + ':' + o[2].getAttribute('id')",
            ),
            Value::String("3:one:two:three".into())
        );
    }

    #[test]
    fn options_is_same_live_object_and_tracks_tree_mutations() {
        let mut realm = realm_with("<select id='s'><option id='one'></option></select>");
        assert_eq!(
            eval(
                &mut realm,
                "var s = document.getElementById('s'); var o = s.options; var n = document.createElement('option'); n.setAttribute('id', 'two'); s.appendChild(n); o === s.options && o.length === 2 && o[1] === n",
            ),
            Value::Boolean(true)
        );
        assert_eq!(eval(&mut realm, "o.item(2)"), Value::Null);
    }

    #[test]
    fn options_follow_the_select_option_list_skip_rules() {
        let mut realm = realm_with("<select id='s'><option id='one'></option><div><option id='div-option'></option></div><option id='two'></option></select>");
        assert_eq!(
            eval(
                &mut realm,
                "var s = document.getElementById('s'); var nested = document.createElement('select'); var inner = document.createElement('option'); nested.appendChild(inner); s.appendChild(nested); s.options.length + ':' + s.options[0].getAttribute('id') + ':' + s.options[1].getAttribute('id')",
            ),
            Value::String("3:one:div-option:two".into())
        );
    }

    #[test]
    fn options_support_named_lookup_and_named_properties() {
        let mut realm = realm_with(
            "<select id='s'><option id='first' name='alias'></option><option name='second'></option></select>",
        );
        assert_eq!(
            eval(
                &mut realm,
                "var o = document.getElementById('s').options; o.namedItem('first') === o[0] && o.alias === o[0] && o.namedItem('second') === o[1] && o.second === o[1]",
            ),
            Value::Boolean(true)
        );
    }

    #[test]
    fn options_mutators_keep_the_collection_live() {
        let mut realm = realm_with("<select id='s'><option id='one'></option></select>");
        assert_eq!(
            eval(
                &mut realm,
                "var s = document.getElementById('s'); var o = s.options; o.length = 3; var n = document.createElement('option'); n.setAttribute('id', 'new'); o[1] = n; o[0] = null; o.add(document.createElement('option'), 0); o.remove(2); o.selectedIndex = 1; o.length + ':' + o[0].getAttribute('id') + ':' + o.selectedIndex",
            ),
            Value::String("2:null:1".into())
        );
    }
}
