//! Activation behavior for user clicks: hyperlinks, submit and reset
//! buttons, checkboxes, and radio buttons.
//!
//! A click's activation target is the clicked element or its nearest
//! ancestor that has activation behavior, so a click on a `<span>` inside an
//! `<a href>` follows the link. Checkboxes and radio buttons change their
//! checkedness before the click listeners run (legacy pre-activation
//! behavior) and restore it when a listener cancels the click; otherwise
//! `input` and `change` fire after the listeners.
//!
//! Checkedness is the `checked` content attribute in this DOM model, so
//! toggling a checkbox also changes `defaultChecked`. Labels do not forward
//! activation to their control.

use std::sync::{Arc, Mutex};

use html::{HTMLDocument, NodeID, NodeKind};
use js::{JsResult, Value};

use super::form_submission::{form_owner, is_disabled, owned_controls, submit};
use super::wrap_element;
use crate::document::Document;
use crate::event::{ClickModifiers, dispatch_event_at, event_object, follow_link};

/// Checkedness recorded before a click's listeners run, so a canceled click
/// can restore it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PreActivation {
    /// The target has no pre-activation behavior.
    None,
    /// A checkbox whose checkedness was toggled from `was_checked`.
    Checkbox { was_checked: bool },
    /// A radio button that was checked; `was_checked` is its old state and
    /// `previous` the radio in its group that was checked before.
    Radio {
        was_checked: bool,
        previous: Option<NodeID>,
    },
}

/// Returns the element whose activation behavior a click on `node` runs:
/// `node` itself or its nearest ancestor with activation behavior. Disabled
/// form controls have none.
pub(crate) fn activation_target(document: &Document, node: NodeID) -> Option<NodeID> {
    let source = document.html_document()?;
    let mut current = Some(node);
    while let Some(id) = current {
        if let Some(name) = html_name(source, id) {
            let has_behavior = match name {
                "a" | "area" => attribute(source, id, "href").is_some(),
                "button" => true,
                "input" => matches!(
                    input_type(source, id).as_str(),
                    "submit" | "image" | "reset" | "checkbox" | "radio" | "button"
                ),
                _ => false,
            };
            if has_behavior {
                return (!is_disabled(source, id)).then_some(id);
            }
        }
        current = source.get_node(id).and_then(|entry| entry.get_parent());
    }
    None
}

/// Runs the legacy pre-activation behavior of checkboxes and radio buttons.
pub(crate) fn pre_activate(document: &Arc<Mutex<Document>>, node: NodeID) -> PreActivation {
    let mut locked = document.lock().unwrap();
    let Some(source) = locked.html_document().cloned() else {
        return PreActivation::None;
    };
    if html_name(&source, node) != Some("input") {
        return PreActivation::None;
    }
    let was_checked = attribute(&source, node, "checked").is_some();
    match input_type(&source, node).as_str() {
        "checkbox" => {
            set_checked(&mut locked, node, !was_checked);
            PreActivation::Checkbox { was_checked }
        }
        "radio" => {
            let previous = radio_group(&source, node)
                .into_iter()
                .find(|radio| *radio != node && attribute(&source, *radio, "checked").is_some());
            if let Some(previous) = previous {
                set_checked(&mut locked, previous, false);
            }
            set_checked(&mut locked, node, true);
            PreActivation::Radio {
                was_checked,
                previous,
            }
        }
        _ => PreActivation::None,
    }
}

/// Restores checkedness after a listener canceled the click.
pub(crate) fn cancel_activation(document: &Arc<Mutex<Document>>, node: NodeID, pre: PreActivation) {
    let mut locked = document.lock().unwrap();
    match pre {
        PreActivation::None => {}
        PreActivation::Checkbox { was_checked } => set_checked(&mut locked, node, was_checked),
        PreActivation::Radio {
            was_checked,
            previous,
        } => {
            set_checked(&mut locked, node, was_checked);
            if let Some(previous) = previous {
                set_checked(&mut locked, previous, true);
            }
        }
    }
}

/// Runs `node`'s activation behavior after an uncanceled click.
///
/// Links navigate (in a new tab for `target="_blank"`, a Ctrl/Cmd-click
/// opening a background tab, or a Shift-click opening a foreground tab),
/// submit buttons submit their form, reset buttons reset it, and checkboxes
/// and radio buttons that changed fire `input` and `change`.
pub(crate) fn activate(
    document: &Arc<Mutex<Document>>,
    node: NodeID,
    pre: PreActivation,
    modifiers: ClickModifiers,
) -> JsResult<()> {
    let (name, kind, form, element) = {
        let locked = document.lock().unwrap();
        let Some(source) = locked.html_document() else {
            return Ok(());
        };
        let Some(name) = html_name(source, node) else {
            return Ok(());
        };
        (
            name.to_owned(),
            input_type(source, node),
            form_owner(source, node),
            locked.element_snapshot(node),
        )
    };
    match name.as_str() {
        "a" | "area" => {
            let (Some(element), Value::Object(target)) = (element, wrap_element(document, node)?)
            else {
                return Ok(());
            };
            let new_tab = if modifiers.ctrl_key || modifiers.meta_key {
                Some(true)
            } else if modifiers.shift_key {
                Some(false)
            } else {
                None
            };
            follow_link(document, &element, &target, new_tab)
        }
        "button" => {
            let button_type = {
                let locked = document.lock().unwrap();
                locked
                    .html_document()
                    .and_then(|source| attribute(source, node, "type"))
                    .unwrap_or_default()
                    .to_ascii_lowercase()
            };
            match (button_type.as_str(), form) {
                ("reset", Some(form)) => reset_form(document, form),
                ("button", _) | (_, None) => Ok(()),
                (_, Some(form)) => submit(document, form, Some(node), false),
            }
        }
        "input" => match (kind.as_str(), form) {
            ("submit" | "image", Some(form)) => submit(document, form, Some(node), false),
            ("reset", Some(form)) => reset_form(document, form),
            ("checkbox", _) | ("radio", _) => {
                let changed = !matches!(
                    pre,
                    PreActivation::Radio {
                        was_checked: true,
                        ..
                    }
                );
                if changed {
                    fire(document, node, "input")?;
                    fire(document, node, "change")?;
                }
                Ok(())
            }
            _ => Ok(()),
        },
        _ => Ok(()),
    }
}

fn reset_form(document: &Arc<Mutex<Document>>, form: NodeID) -> JsResult<()> {
    let Value::Object(target) = wrap_element(document, form)? else {
        return Ok(());
    };
    let event = event_object("reset".to_owned(), true, true);
    let snapshot = document.lock().unwrap().clone();
    if matches!(
        dispatch_event_at(&snapshot, Some(form), &target, &[Value::Object(event)])?,
        Value::Boolean(false)
    ) {
        return Ok(());
    }
    let mut locked = document.lock().unwrap();
    let controls = locked
        .html_document()
        .map(|source| owned_controls(source, form))
        .unwrap_or_default();
    for control in controls {
        locked.reset_input_value(control);
    }
    Ok(())
}

/// Fires a bubbling, non-cancelable event named `event_type` at `node`.
pub(crate) fn fire(
    document: &Arc<Mutex<Document>>,
    node: NodeID,
    event_type: &str,
) -> JsResult<()> {
    let Value::Object(target) = wrap_element(document, node)? else {
        return Ok(());
    };
    let event = event_object(event_type.to_owned(), true, false);
    let snapshot = document.lock().unwrap().clone();
    dispatch_event_at(&snapshot, Some(node), &target, &[Value::Object(event)])?;
    Ok(())
}

fn set_checked(document: &mut Document, node: NodeID, checked: bool) {
    let result = if checked {
        document.set_attribute(node, "checked", "").map(|_| ())
    } else {
        document.remove_attribute(node, "checked").map(|_| ())
    };
    if let Err(error) = result {
        log::warn!("could not change checkedness: {error}");
    }
}

/// Radio buttons in the same group as `radio`: same form owner and name.
fn radio_group(source: &HTMLDocument, radio: NodeID) -> Vec<NodeID> {
    let Some(name) = attribute(source, radio, "name").filter(|name| !name.is_empty()) else {
        return vec![radio];
    };
    let owner = form_owner(source, radio);
    source
        .get_nodes()
        .iter()
        .enumerate()
        .map(|(index, _)| NodeID::new(index))
        .filter(|node| {
            html_name(source, *node) == Some("input")
                && input_type(source, *node) == "radio"
                && attribute(source, *node, "name").as_deref() == Some(name.as_str())
                && form_owner(source, *node) == owner
        })
        .collect()
}

fn input_type(source: &HTMLDocument, node: NodeID) -> String {
    attribute(source, node, "type")
        .unwrap_or_default()
        .to_ascii_lowercase()
}

fn html_name(source: &HTMLDocument, node: NodeID) -> Option<&str> {
    match source.get_node(node)?.get_kind() {
        NodeKind::Element(element) if *element.get_namespace() == html::Namespace::Html => {
            Some(element.get_name().as_str())
        }
        _ => None,
    }
}

fn attribute(source: &HTMLDocument, node: NodeID, name: &str) -> Option<String> {
    let NodeKind::Element(element) = source.get_node(node)?.get_kind() else {
        return None;
    };
    element
        .get_attributes()
        .iter()
        .find(|attribute| attribute.get_name() == name)
        .map(|attribute| attribute.get_value().clone())
}
