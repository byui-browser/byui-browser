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

/// The text behind a `CSSStyleDeclaration`: an element's `style` attribute
/// or the body of a style rule in a style sheet.
pub(crate) trait DeclarationBlock: Send + Sync {
    /// The current declarations as CSS text, such as `color: red;`.
    fn text(&self) -> String;
    /// Replaces the declarations with `text`.
    fn set_text(&self, text: &str);
}

/// An element's `style` content attribute.
struct StyleAttribute {
    node: NodeID,
    document: Arc<Mutex<Document>>,
}

impl DeclarationBlock for StyleAttribute {
    fn text(&self) -> String {
        self.document
            .lock()
            .unwrap()
            .element_snapshot(self.node)
            .and_then(|element| element.get_attribute("style").map(str::to_owned))
            .unwrap_or_default()
    }

    fn set_text(&self, text: &str) {
        let result = self
            .document
            .lock()
            .unwrap()
            .set_attribute(self.node, "style", text);
        if let Err(error) = result {
            log::debug!("inline style update failed: {error}");
        }
    }
}

/// Builds the live `style` object for `node`.
pub(super) fn style_object(node: NodeID, document: &Arc<Mutex<Document>>) -> Object {
    declaration_object(Arc::new(StyleAttribute {
        node,
        document: Arc::clone(document),
    }))
}

/// Builds a live `CSSStyleDeclaration` object over `block`.
pub(crate) fn declaration_object(block: Arc<dyn DeclarationBlock>) -> Object {
    let style = Object::new();

    let text_block = Arc::clone(&block);
    let text_set_block = Arc::clone(&block);
    style.define_accessor(
        "cssText",
        // The text as written, until a style write rewrites it.
        Arc::new(move || Ok(Value::String(text_block.text()))),
        Some(Arc::new(move |value| {
            let parsed = parse_inline_style(&value.to_string());
            write(&*text_set_block, &parsed);
            Ok(())
        })),
    );
    let length_block = Arc::clone(&block);
    style.define_accessor(
        "length",
        Arc::new(move || Ok(Value::Number(declarations(&*length_block).len() as f64))),
        None,
    );
    let get_block = Arc::clone(&block);
    style.set_method(
        "getPropertyValue",
        Arc::new(move |arguments| {
            let name = css_name(&arguments.first().map(Value::to_string).unwrap_or_default());
            Ok(Value::String(lookup(&*get_block, &name)))
        }),
    );
    style.set_method(
        "getPropertyPriority",
        Arc::new(|_| Ok(Value::String(String::new()))),
    );
    let set_block = Arc::clone(&block);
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
            update(&*set_block, &name, &value);
            Ok(Value::Undefined)
        }),
    );
    let remove_block = Arc::clone(&block);
    style.set_method(
        "removeProperty",
        Arc::new(move |arguments| {
            let name = css_name(&arguments.first().map(Value::to_string).unwrap_or_default());
            let old = lookup(&*remove_block, &name);
            update(&*remove_block, &name, "");
            Ok(Value::String(old))
        }),
    );
    let item_block = Arc::clone(&block);
    style.set_method(
        "item",
        Arc::new(move |arguments| {
            let index = match arguments.first() {
                Some(Value::Number(index)) if *index >= 0.0 => *index as usize,
                _ => 0,
            };
            Ok(Value::String(
                declarations(&*item_block)
                    .get(index)
                    .map(|(name, _)| name.clone())
                    .unwrap_or_default(),
            ))
        }),
    );

    let hook_get_block = Arc::clone(&block);
    let hook_set_block = Arc::clone(&block);
    let hook_keys_block = block;
    style.set_property_hooks(
        Arc::new(move |property| {
            if !is_property_name(property) {
                return Ok(None);
            }
            Ok(Some(Value::String(lookup(
                &*hook_get_block,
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
            update(&*hook_set_block, &css_name(property), &value);
            Ok(true)
        }),
        Arc::new(move || {
            Ok(declarations(&*hook_keys_block)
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

fn declarations(block: &dyn DeclarationBlock) -> Vec<(String, String)> {
    parse_inline_style(&block.text())
}

fn lookup(block: &dyn DeclarationBlock, name: &str) -> String {
    declarations(block)
        .into_iter()
        .find(|(declared, _)| declared == name)
        .map(|(_, value)| value)
        .unwrap_or_default()
}

/// Sets (or, for an empty value, removes) one declaration.
fn update(block: &dyn DeclarationBlock, name: &str, value: &str) {
    let mut parsed = declarations(block);
    let value = value.trim();
    match parsed.iter_mut().find(|(declared, _)| declared == name) {
        Some(entry) if !value.is_empty() => entry.1 = value.to_owned(),
        Some(_) => parsed.retain(|(declared, _)| declared != name),
        None if !value.is_empty() => parsed.push((name.to_owned(), value.to_owned())),
        None => return,
    }
    write(block, &parsed);
}

fn serialize(declarations: &[(String, String)]) -> String {
    declarations
        .iter()
        .map(|(name, value)| format!("{name}: {value};"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn write(block: &dyn DeclarationBlock, declarations: &[(String, String)]) {
    block.set_text(&serialize(declarations));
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
