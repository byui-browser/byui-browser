//! `ElementCSSInlineStyle.style`: a live view of the element's `style`
//! content attribute.
//!
//! Reads parse the current attribute; writes (`el.style.display = 'none'`,
//! `cssText`, `setProperty()`, `removeProperty()`) rewrite the attribute
//! through [`Document::set_attribute`], so style recalculation and layout
//! see them (subject to the document's inline style policy). Property names
//! are accepted in camelCase (`backgroundColor`) and, through the methods,
//! in CSS form (`background-color`).
//!
//! Limitations: values are not validated or serialized canonically; an
//! unknown camelCase name reads as "" rather than `undefined`; `!important`
//! priorities are kept as part of the value text; and shorthands are not
//! expanded into longhands.

use std::sync::{Arc, Mutex};

use html::NodeID;
use js::{Object, Value};

use crate::document::Document;

use super::{css_property_to_js, parse_inline_style};

/// Builds the live `style` object for `node`.
pub(super) fn style_object(node: NodeID, document: &Arc<Mutex<Document>>) -> Object {
    let style = Object::new();

    let text_document = Arc::clone(document);
    let text_set_document = Arc::clone(document);
    style.define_accessor(
        "cssText",
        Arc::new(move || {
            // The attribute text as written, until a style write rewrites it.
            Ok(Value::String(
                text_document
                    .lock()
                    .unwrap()
                    .element_snapshot(node)
                    .and_then(|element| element.get_attribute("style").map(str::to_owned))
                    .unwrap_or_default(),
            ))
        }),
        Some(Arc::new(move |value| {
            let parsed = parse_inline_style(&value.to_string());
            write(&text_set_document, node, &parsed);
            Ok(())
        })),
    );
    let length_document = Arc::clone(document);
    style.define_accessor(
        "length",
        Arc::new(move || {
            Ok(Value::Number(
                declarations(&length_document, node).len() as f64
            ))
        }),
        None,
    );

    let get_document = Arc::clone(document);
    style.set_method(
        "getPropertyValue",
        Arc::new(move |arguments| {
            let name = css_name(&arguments.first().map(Value::to_string).unwrap_or_default());
            Ok(Value::String(lookup(&get_document, node, &name)))
        }),
    );
    let set_document = Arc::clone(document);
    style.set_method(
        "setProperty",
        Arc::new(move |arguments| {
            let name = css_name(&arguments.first().map(Value::to_string).unwrap_or_default());
            let mut value = match arguments.get(1) {
                None | Some(Value::Null | Value::Undefined) => String::new(),
                Some(value) => value.to_string(),
            };
            if let Some(Value::String(priority)) = arguments.get(2)
                && priority.eq_ignore_ascii_case("important")
                && !value.is_empty()
            {
                value.push_str(" !important");
            }
            update(&set_document, node, &name, &value);
            Ok(Value::Undefined)
        }),
    );
    let remove_document = Arc::clone(document);
    style.set_method(
        "removeProperty",
        Arc::new(move |arguments| {
            let name = css_name(&arguments.first().map(Value::to_string).unwrap_or_default());
            let old = lookup(&remove_document, node, &name);
            update(&remove_document, node, &name, "");
            Ok(Value::String(old))
        }),
    );
    let item_document = Arc::clone(document);
    style.set_method(
        "item",
        Arc::new(move |arguments| {
            let index = match arguments.first() {
                Some(Value::Number(index)) if *index >= 0.0 => *index as usize,
                _ => 0,
            };
            Ok(Value::String(
                declarations(&item_document, node)
                    .get(index)
                    .map(|(name, _)| name.clone())
                    .unwrap_or_default(),
            ))
        }),
    );

    let hook_get_document = Arc::clone(document);
    let hook_set_document = Arc::clone(document);
    let hook_keys_document = Arc::clone(document);
    style.set_property_hooks(
        Arc::new(move |property| {
            if !is_property_name(property) {
                return Ok(None);
            }
            Ok(Some(Value::String(lookup(
                &hook_get_document,
                node,
                &css_name(property),
            ))))
        }),
        Arc::new(move |property, value| {
            if !is_property_name(property) {
                return Ok(false);
            }
            let value = match value {
                Value::Null | Value::Undefined => String::new(),
                value => value.to_string(),
            };
            update(&hook_set_document, node, &css_name(property), &value);
            Ok(true)
        }),
        Arc::new(move || {
            Ok(declarations(&hook_keys_document, node)
                .into_iter()
                .map(|(name, _)| css_property_to_js(&name))
                .collect())
        }),
    );
    style
}

/// Whether `property` looks like a camelCase CSS property name, such as
/// `display` or `webkitTransform`, rather than an index or symbol key.
fn is_property_name(property: &str) -> bool {
    property
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_lowercase())
        && property
            .chars()
            .all(|character| character.is_ascii_alphanumeric())
}

/// Converts a camelCase or CSS property name to its CSS (kebab-case) form.
fn css_name(property: &str) -> String {
    if property.contains('-') {
        return property.trim().to_ascii_lowercase();
    }
    let mut name = String::with_capacity(property.len() + 4);
    for character in property.chars() {
        if character.is_ascii_uppercase() {
            name.push('-');
            name.push(character.to_ascii_lowercase());
        } else {
            name.push(character);
        }
    }
    // `webkitTransform` maps to `-webkit-transform`.
    for prefix in ["webkit-", "moz-", "ms-"] {
        if name.starts_with(prefix) {
            name.insert(0, '-');
            break;
        }
    }
    if name == "css-float" {
        name = "float".into();
    }
    name
}

fn declarations(document: &Arc<Mutex<Document>>, node: NodeID) -> Vec<(String, String)> {
    let text = document
        .lock()
        .unwrap()
        .element_snapshot(node)
        .and_then(|element| element.get_attribute("style").map(str::to_owned))
        .unwrap_or_default();
    parse_inline_style(&text)
}

fn lookup(document: &Arc<Mutex<Document>>, node: NodeID, name: &str) -> String {
    declarations(document, node)
        .into_iter()
        .find(|(declared, _)| declared == name)
        .map(|(_, value)| value)
        .unwrap_or_default()
}

/// Sets (or, for an empty value, removes) one declaration.
fn update(document: &Arc<Mutex<Document>>, node: NodeID, name: &str, value: &str) {
    let mut parsed = declarations(document, node);
    let value = value.trim();
    match parsed.iter_mut().find(|(declared, _)| declared == name) {
        Some(entry) if !value.is_empty() => entry.1 = value.to_owned(),
        Some(_) => parsed.retain(|(declared, _)| declared != name),
        None if !value.is_empty() => parsed.push((name.to_owned(), value.to_owned())),
        None => return,
    }
    write(document, node, &parsed);
}

fn serialize(declarations: &[(String, String)]) -> String {
    declarations
        .iter()
        .map(|(name, value)| format!("{name}: {value};"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn write(document: &Arc<Mutex<Document>>, node: NodeID, declarations: &[(String, String)]) {
    let result = document
        .lock()
        .unwrap()
        .set_attribute(node, "style", &serialize(declarations));
    if let Err(error) = result {
        log::debug!("inline style update failed: {error}");
    }
}

#[cfg(test)]
mod tests {
    use html::parse_raw_html;
    use js::{Realm, Value};

    use crate::document::{Document, register_document};

    #[test]
    fn style_writes_update_the_style_attribute() {
        let mut realm = Realm::new();
        register_document(
            &mut realm,
            Document::from_html_document(&parse_raw_html(
                "<div id='d' style='color: red; margin-top: 2px'></div>",
            )),
        )
        .unwrap();
        assert_eq!(
            realm.evaluate_script(
                "var d = document.getElementById('d'); var before = d.style.marginTop + d.style.display;\
                 d.style.display = 'none'; d.style.color = '';\
                 d.style.setProperty('background-color', 'blue');\
                 before + '|' + d.getAttribute('style') + '|' + d.style.backgroundColor + '|' +\
                 d.style.getPropertyValue('display')"
            ),
            Ok(Value::String(
                "2px|margin-top: 2px; display: none; background-color: blue;|blue|none".into()
            ))
        );
    }
}
