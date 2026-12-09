//! HTML form submission: `form.submit()`, `form.requestSubmit()`, submit
//! button activation, and implicit submission (Enter in a text field).
//!
//! The algorithm follows the HTML Standard's "submit" steps for the subset of
//! forms this engine models:
//!
//! - `requestSubmit()`, submit buttons, and implicit submission run
//!   interactive constraint validation (unless `novalidate`/`formnovalidate`)
//!   and fire a cancelable, bubbling `submit` event whose `submitter` is the
//!   submit button (or `null`). `form.submit()` does neither.
//! - The entry list holds the form's successful controls in tree order:
//!   named, non-disabled controls; checked checkboxes and radio buttons;
//!   selected options; the submitter's own `name=value` (or `name.x`/`name.y`
//!   for an image button); `_charset_` hidden inputs; `dirname` entries.
//! - Names and values are encoded with the form's `accept-charset` (first
//!   supported label) or the document's character encoding, falling back to
//!   UTF-8, and serialized as `application/x-www-form-urlencoded` (spaces as
//!   `+`). Characters the encoding cannot represent become HTML numeric
//!   character references, as in browsers.
//! - The submitter's `formaction`, `formmethod`, `formenctype`, `formtarget`,
//!   and `formnovalidate` override the form's attributes.
//! - A GET submission replaces the action URL's query and navigates through
//!   the document's `Location`, so `beforeunload`, fragment navigation, and
//!   history behave like `location.href = url`. `target="_blank"` (or any
//!   other name that is not `_self`, `_top`, or `_parent`) opens a new tab
//!   through [`Document::set_new_context_navigation`] instead.
//!
//! Limitations: the browser's navigation pipeline only performs GET
//! requests, so `method="post"` submissions are logged and not navigated;
//! `method="dialog"` closes nothing because `<dialog>` is not modeled; file
//! inputs contribute an empty value; the `formdata` event is not fired; and
//! the HTML Standard's `constructing entry list` flag is not modeled.
//! A disabled `<fieldset>`
//! disables all of its descendant controls, including ones inside its first
//! `<legend>`.

use std::sync::{Arc, Mutex};

use html::{HTMLDocument, NodeID, NodeKind};
use js::{JsError, JsResult, Object, Value};

use super::{Element, wrap_element};
use crate::document::Document;
use crate::event::{dispatch_event_at, event_object};
use crate::location::NavigationBehavior;

/// Installs `HTMLFormElement.submit()` and `requestSubmit()` on form
/// wrappers, and the read-only `form` owner property on form-associated
/// control wrappers.
pub(super) fn install(object: &Object, element: &Element, document: &Arc<Mutex<Document>>) {
    if element.namespace != html::Namespace::Html {
        return;
    }
    let node = element.node;
    if element.local_name == "form" {
        let submit_document = Arc::clone(document);
        object.set_method(
            "submit",
            Arc::new(move |_| {
                submit(&submit_document, node, None, true)?;
                Ok(Value::Undefined)
            }),
        );
        object.set_method("requestSubmit", Arc::new(request_submit));
        return;
    }
    if is_listed(&element.local_name) {
        let owner_document = Arc::clone(document);
        object.define_accessor(
            "form",
            Arc::new(move || {
                let owner = {
                    let document = owner_document.lock().unwrap();
                    document
                        .html_document()
                        .and_then(|source| form_owner(source, node))
                };
                match owner {
                    Some(form) => wrap_element(&owner_document, form),
                    None => Ok(Value::Null),
                }
            }),
            None,
        );
    }
}

fn request_submit(arguments: &[Value]) -> JsResult<Value> {
    let (document, form) = crate::node::node_of(&js::runtime::host_this())
        .map_err(|_| crate::interfaces::illegal_invocation())?;
    if !document
        .lock()
        .unwrap()
        .element_snapshot(form)
        .is_some_and(|element| {
            element.namespace == html::Namespace::Html && element.local_name == "form"
        })
    {
        return Err(crate::interfaces::illegal_invocation());
    }
    let submitter = match arguments.first() {
        None | Some(Value::Undefined | Value::Null) => None,
        Some(value) => Some(submitter_node(&document, form, value)?),
    };
    submit(&document, form, submitter, false)?;
    Ok(Value::Undefined)
}

/// Resolves the `submitter` argument of `requestSubmit()`, which must be a
/// submit button owned by `form`.
fn submitter_node(
    document: &Arc<Mutex<Document>>,
    form: NodeID,
    submitter: &Value,
) -> JsResult<NodeID> {
    let invalid = || {
        JsError::thrown(crate::interfaces::type_error(
            "requestSubmit() expects a submit button",
        ))
    };
    let (owner, node) = crate::node::node_of(submitter).map_err(|_| invalid())?;
    let current = owner.lock().unwrap();
    let source = current.html_document().ok_or_else(invalid)?;
    if !is_submit_button(source, node) {
        return Err(invalid());
    }
    if !Arc::ptr_eq(document, &owner) || form_owner(source, node) != Some(form) {
        return Err(exception(
            "NotFoundError",
            "requestSubmit() submitter is not owned by this form",
        ));
    }
    Ok(node)
}

struct FiringSubmit<'a>(&'a Mutex<Document>, NodeID);

impl Drop for FiringSubmit<'_> {
    fn drop(&mut self) {
        self.0.lock().unwrap().firing_submit_events.remove(&self.1);
    }
}

/// Creates a thrown DOM-style exception with `name` and `message`.
fn exception(name: &str, message: &str) -> JsError {
    let object = Object::new();
    object.set("name", Value::String(name.into()));
    object.set("message", Value::String(message.into()));
    JsError::thrown(Value::Object(object))
}

/// Submits `form` as the HTML "submit" algorithm does.
///
/// `submitter` is the submit button that caused the submission, if any.
/// `from_submit_method` is `true` for `form.submit()`, which skips
/// validation and the `submit` event.
pub(crate) fn submit(
    document: &Arc<Mutex<Document>>,
    form: NodeID,
    submitter: Option<NodeID>,
    from_submit_method: bool,
) -> JsResult<()> {
    if !document.lock().unwrap().is_connected(form) {
        log::debug!("form submission skipped: the form is not connected");
        return Ok(());
    }
    if !from_submit_method {
        if !document.lock().unwrap().firing_submit_events.insert(form) {
            return Ok(());
        }
        let _firing = FiringSubmit(document, form);
        let novalidate = {
            let document = document.lock().unwrap();
            let source = document.html_document();
            source.is_some_and(|source| {
                attribute(source, form, "novalidate").is_some()
                    || submitter.is_some_and(|submitter| {
                        attribute(source, submitter, "formnovalidate").is_some()
                    })
            })
        };
        if !novalidate
            && matches!(
                super::check_validity::validate_form(document, form)?,
                Value::Boolean(false)
            )
        {
            log::debug!("form submission stopped: a control is invalid");
            return Ok(());
        }
        let Value::Object(target) = wrap_element(document, form)? else {
            return Ok(());
        };
        let submitter_value = match submitter {
            Some(submitter) => wrap_element(document, submitter)?,
            None => Value::Null,
        };
        let event = event_object("submit".to_owned(), true, true);
        crate::event_interfaces::set_interface(&event, "SubmitEvent");
        event.set_read_only("submitter", submitter_value);
        event.set_read_only("isTrusted", Value::Boolean(true));
        let snapshot = document.lock().unwrap().clone();
        let allowed = dispatch_event_at(&snapshot, Some(form), &target, &[Value::Object(event)])?;
        if matches!(allowed, Value::Boolean(false)) {
            log::debug!("form submission canceled by a submit listener");
            return Ok(());
        }
        if !document.lock().unwrap().is_connected(form) {
            return Ok(());
        }
    }

    let Some(plan) = plan_submission(document, form, submitter) else {
        return Ok(());
    };
    navigate(document, plan)
}

/// A resolved form submission, ready to navigate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SubmissionPlan {
    /// The destination, including the encoded query for GET submissions.
    pub(crate) url: net::Url,
    /// `get`, `post`, or `dialog`.
    pub(crate) method: String,
    /// The urlencoded body for POST submissions.
    pub(crate) body: Option<String>,
    /// The lowercase target browsing context name (`""` for the current one).
    pub(crate) target: String,
}

/// Builds the entry list and destination for submitting `form`.
pub(crate) fn plan_submission(
    document: &Arc<Mutex<Document>>,
    form: NodeID,
    submitter: Option<NodeID>,
) -> Option<SubmissionPlan> {
    let document_url = crate::node::document_url(document);
    let base_url = crate::node::base_uri(document);
    let mut locked = document.lock().unwrap();
    let source = locked.html_document()?.clone();
    let override_attribute = |submitter_name: &str, form_name: &str| {
        submitter
            .and_then(|submitter| attribute(&source, submitter, submitter_name))
            .or_else(|| attribute(&source, form, form_name))
    };

    let encoding = attribute(&source, form, "accept-charset")
        .and_then(|labels| {
            labels
                .split_ascii_whitespace()
                .find_map(|label| encoding_rs::Encoding::for_label(label.as_bytes()))
        })
        .unwrap_or_else(|| locked.encoding());
    // Forms never submit in UTF-16; the Standard substitutes UTF-8.
    let encoding = encoding.output_encoding();

    let entries = entry_list(&mut locked, &source, form, submitter, encoding);
    drop(locked);

    let action = override_attribute("formaction", "action").unwrap_or_default();
    let action = if action.trim().is_empty() {
        document_url
    } else {
        action
    };
    let Ok(mut url) = net::Url::parse(&base_url)
        .and_then(|base| base.join(action.trim()))
        .or_else(|_| net::Url::parse(action.trim()))
    else {
        log::debug!("form submission skipped: invalid action URL {action:?}");
        return None;
    };
    let method = match override_attribute("formmethod", "method")
        .map(|method| method.to_ascii_lowercase())
        .as_deref()
    {
        Some("post") => "post",
        Some("dialog") => "dialog",
        _ => "get",
    }
    .to_owned();
    let target = override_attribute("formtarget", "target")
        .or_else(|| base_target(&source))
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let serialized = urlencoded(&entries, encoding);
    let body = if method == "get" {
        url.set_query(Some(&serialized));
        None
    } else {
        Some(serialized)
    };
    Some(SubmissionPlan {
        url,
        method,
        body,
        target,
    })
}

/// Starts the navigation a submission plan describes.
fn navigate(document: &Arc<Mutex<Document>>, plan: SubmissionPlan) -> JsResult<()> {
    match plan.url.scheme() {
        "javascript" | "mailto" => {
            log::debug!(
                "form submission to a {} URL is not supported",
                plan.url.scheme()
            );
            return Ok(());
        }
        _ => {}
    }
    match plan.method.as_str() {
        "dialog" => {
            log::debug!("form method=dialog does nothing: <dialog> is not modeled");
            return Ok(());
        }
        "post" => {
            log::warn!(
                "form POST submission to {} not sent: the navigation pipeline only performs GET",
                plan.url
            );
            return Ok(());
        }
        _ => {}
    }
    log::debug!("form submission navigates to {}", plan.url);
    if !matches!(plan.target.as_str(), "" | "_self" | "_top" | "_parent") {
        let navigate = document.lock().unwrap().new_context_navigation();
        match navigate {
            Some(navigate) => navigate(plan.url, NavigationBehavior::NewTab { background: false }),
            None => log::debug!("form target {:?} needs a new browsing context", plan.target),
        }
        return Ok(());
    }
    let location = document
        .lock()
        .unwrap()
        .script_bindings()
        .and_then(|bindings| bindings.document.get("location"));
    if let Some(Value::Object(location)) = location {
        location.set_property("href", Value::String(plan.url.to_string()))?;
    }
    Ok(())
}

/// Implicit submission for a form `control`, as when the user presses Enter
/// in a text field.
///
/// The form's default button (its first submit button in tree order) is
/// clicked when it exists and is enabled; a disabled default button blocks
/// submission. Without a default button the form is submitted only when it
/// has at most one field that blocks implicit submission. Returns whether a
/// submission was attempted.
pub(crate) fn implicit_submission(
    document: &Arc<Mutex<Document>>,
    control: NodeID,
) -> JsResult<bool> {
    let (form, default_button, blocking_fields) = {
        let document = document.lock().unwrap();
        let Some(source) = document.html_document() else {
            return Ok(false);
        };
        let Some(form) = form_owner(source, control) else {
            return Ok(false);
        };
        let controls = owned_controls(source, form);
        let default_button = controls
            .iter()
            .copied()
            .find(|node| is_submit_button(source, *node));
        let blocking = controls
            .iter()
            .filter(|node| blocks_implicit_submission(source, **node))
            .count();
        (form, default_button, blocking)
    };
    match default_button {
        Some(button) => {
            let disabled = document
                .lock()
                .unwrap()
                .html_document()
                .is_some_and(|source| is_disabled(source, button));
            if disabled {
                return Ok(false);
            }
            crate::event::dispatch_click_at_live(document, button)?;
            Ok(true)
        }
        None if blocking_fields <= 1 => {
            submit(document, form, None, false)?;
            Ok(true)
        }
        None => Ok(false),
    }
}

/// The entry list of the `<form>` element wrapper `value`, as the
/// `FormData(form)` constructor builds it (no submitter). Returns `None` when
/// `value` is not an HTML form element.
pub(crate) fn form_entries(value: &Value) -> Option<Vec<(String, String)>> {
    let (document, form) = crate::node::node_of(value).ok()?;
    let mut locked = document.lock().unwrap();
    let is_form = locked.element_snapshot(form).is_some_and(|element| {
        element.namespace == html::Namespace::Html && element.local_name == "form"
    });
    if !is_form {
        return None;
    }
    let source = locked.html_document()?.clone();
    let encoding = locked.encoding().output_encoding();
    Some(entry_list(&mut locked, &source, form, None, encoding))
}

/// Builds the form's entry list in tree order.
fn entry_list(
    document: &mut Document,
    source: &HTMLDocument,
    form: NodeID,
    submitter: Option<NodeID>,
    encoding: &'static encoding_rs::Encoding,
) -> Vec<(String, String)> {
    let mut entries = Vec::new();
    for field in owned_controls(source, form) {
        let Some(NodeKind::Element(element)) = source.get_node(field).map(|node| node.get_kind())
        else {
            continue;
        };
        if has_ancestor_named(source, field, "datalist") || is_disabled(source, field) {
            continue;
        }
        let local_name = element.get_name().as_str();
        let input_type = (local_name == "input").then(|| {
            attribute(source, field, "type")
                .unwrap_or_default()
                .to_ascii_lowercase()
        });
        let is_button = local_name == "button"
            || matches!(
                input_type.as_deref(),
                Some("button" | "reset" | "submit" | "image")
            );
        if is_button && Some(field) != submitter {
            continue;
        }
        if matches!(input_type.as_deref(), Some("checkbox" | "radio"))
            && attribute(source, field, "checked").is_none()
        {
            continue;
        }
        if local_name == "object" || local_name == "fieldset" || local_name == "output" {
            continue;
        }
        let name = attribute(source, field, "name").unwrap_or_default();
        if input_type.as_deref() == Some("image") {
            let prefix = if name.is_empty() {
                String::new()
            } else {
                format!("{name}.")
            };
            // The activation coordinates are not tracked; browsers send the
            // click offset within the image.
            entries.push((format!("{prefix}x"), "0".to_owned()));
            entries.push((format!("{prefix}y"), "0".to_owned()));
            continue;
        }
        if name.is_empty() {
            continue;
        }
        match local_name {
            "select" => {
                for (value, _) in selected_options(document, source, field) {
                    entries.push((name.clone(), value));
                }
            }
            "textarea" => {
                let value = document.textarea_value(field).unwrap_or_default();
                entries.push((name.clone(), value));
                push_dirname(source, field, &mut entries);
            }
            "button" => {
                entries.push((name, attribute(source, field, "value").unwrap_or_default()));
            }
            _ => match input_type.as_deref().unwrap_or_default() {
                "checkbox" | "radio" => entries.push((
                    name,
                    attribute(source, field, "value").unwrap_or_else(|| "on".to_owned()),
                )),
                "file" => entries.push((name, String::new())),
                "hidden" if name.eq_ignore_ascii_case("_charset_") => {
                    entries.push((name, encoding.name().to_owned()));
                }
                _ => {
                    let value = document.input_value(field).unwrap_or_default();
                    entries.push((name.clone(), value));
                    if matches!(
                        input_type.as_deref().unwrap_or_default(),
                        "" | "text" | "search"
                    ) {
                        push_dirname(source, field, &mut entries);
                    }
                }
            },
        }
    }
    entries
}

fn push_dirname(source: &HTMLDocument, field: NodeID, entries: &mut Vec<(String, String)>) {
    if let Some(dirname) = attribute(source, field, "dirname").filter(|name| !name.is_empty()) {
        // Text direction is not tracked; left-to-right is the default.
        entries.push((dirname, "ltr".to_owned()));
    }
}

/// Returns `(value, node)` for each selected, enabled option of a select.
fn selected_options(
    document: &Document,
    source: &HTMLDocument,
    select: NodeID,
) -> Vec<(String, NodeID)> {
    let mut options = Vec::new();
    collect_options(source, select, &mut options);
    let mut selected: Vec<NodeID> = options
        .iter()
        .copied()
        .filter(|option| document.option_selected(*option))
        .collect();
    let multiple = attribute(source, select, "multiple").is_some();
    let size = attribute(source, select, "size")
        .and_then(|size| size.trim().parse::<u32>().ok())
        .unwrap_or(0);
    if selected.is_empty() && !multiple && size <= 1 {
        // A drop-down select always has a selected option: the first
        // enabled one when none is selected explicitly.
        selected.extend(
            options
                .iter()
                .copied()
                .find(|option| !option_disabled(source, *option)),
        );
    } else if !multiple && selected.len() > 1 {
        // The last selected option wins in a single-select.
        selected = vec![*selected.last().expect("non-empty")];
    }
    selected
        .into_iter()
        .filter(|option| !option_disabled(source, *option))
        .map(|option| (option_value(source, option), option))
        .collect()
}

fn collect_options(source: &HTMLDocument, node: NodeID, options: &mut Vec<NodeID>) {
    let Some(entry) = source.get_node(node) else {
        return;
    };
    for child in entry.get_children() {
        match source.get_node(*child).map(|node| node.get_kind()) {
            Some(NodeKind::Element(element)) if element.get_name() == "option" => {
                options.push(*child);
            }
            Some(NodeKind::Element(element)) if element.get_name() == "optgroup" => {
                collect_options(source, *child, options);
            }
            _ => {}
        }
    }
}

fn option_disabled(source: &HTMLDocument, option: NodeID) -> bool {
    attribute(source, option, "disabled").is_some()
        || source
            .get_node(option)
            .and_then(|node| node.get_parent())
            .is_some_and(|parent| {
                element_name(source, parent) == Some("optgroup")
                    && attribute(source, parent, "disabled").is_some()
            })
}

fn option_value(source: &HTMLDocument, option: NodeID) -> String {
    attribute(source, option, "value").unwrap_or_else(|| {
        source
            .text_content(option)
            .unwrap_or_default()
            .split_ascii_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    })
}

/// Serializes `entries` as `application/x-www-form-urlencoded` in
/// `encoding`: line breaks become CRLF, unmappable characters become numeric
/// character references, spaces become `+`, and other bytes outside
/// `*-._` and ASCII alphanumerics are percent-encoded.
pub(crate) fn urlencoded(
    entries: &[(String, String)],
    encoding: &'static encoding_rs::Encoding,
) -> String {
    let mut output = String::new();
    for (name, value) in entries {
        if !output.is_empty() {
            output.push('&');
        }
        percent_encode(&normalize_newlines(name), encoding, &mut output);
        output.push('=');
        percent_encode(&normalize_newlines(value), encoding, &mut output);
    }
    output
}

fn normalize_newlines(value: &str) -> String {
    value
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\n', "\r\n")
}

fn percent_encode(value: &str, encoding: &'static encoding_rs::Encoding, output: &mut String) {
    let (bytes, _, _) = encoding.encode(value);
    for byte in bytes.iter() {
        match byte {
            b' ' => output.push('+'),
            b'*' | b'-' | b'.' | b'_' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' => {
                output.push(char::from(*byte));
            }
            _ => output.push_str(&format!("%{byte:02X}")),
        }
    }
}

/// Returns the listed elements whose form owner is `form`, in tree order.
pub(crate) fn owned_controls(source: &HTMLDocument, form: NodeID) -> Vec<NodeID> {
    let mut controls = Vec::new();
    let mut stack = vec![*source.get_root()];
    while let Some(node) = stack.pop() {
        let Some(entry) = source.get_node(node) else {
            continue;
        };
        if let NodeKind::Element(element) = entry.get_kind()
            && is_listed(element.get_name())
            && form_owner(source, node) == Some(form)
        {
            controls.push(node);
        }
        stack.extend(entry.get_children().iter().rev().copied());
    }
    controls
}

/// Returns the form owner of a form-associated element: the form named by
/// its `form` attribute, else its nearest `<form>` ancestor.
pub(crate) fn form_owner(source: &HTMLDocument, control: NodeID) -> Option<NodeID> {
    if let Some(form_id) = attribute(source, control, "form") {
        if form_id.is_empty() {
            return None;
        }
        let mut stack = vec![*source.get_root()];
        while let Some(node) = stack.pop() {
            let Some(entry) = source.get_node(node) else {
                continue;
            };
            if attribute(source, node, "id").as_deref() == Some(form_id.as_str()) {
                return (element_name(source, node) == Some("form")).then_some(node);
            }
            stack.extend(entry.get_children().iter().rev().copied());
        }
        return None;
    }
    let mut current = source.get_node(control).and_then(|node| node.get_parent());
    while let Some(node) = current {
        if element_name(source, node) == Some("form") {
            return Some(node);
        }
        current = source.get_node(node).and_then(|entry| entry.get_parent());
    }
    None
}

/// Whether `node` is a submit button: `<button>` with a missing, invalid, or
/// `submit` type, or `<input type=submit|image>`.
pub(crate) fn is_submit_button(source: &HTMLDocument, node: NodeID) -> bool {
    let kind = attribute(source, node, "type").map(|kind| kind.to_ascii_lowercase());
    match element_name(source, node) {
        Some("button") => match kind.as_deref() {
            Some("submit") => true,
            Some("reset" | "button") => false,
            _ => {
                attribute(source, node, "command").is_none()
                    && attribute(source, node, "commandfor").is_none()
                    && source
                        .get_node(node)
                        .and_then(|node| node.get_parent())
                        .is_none_or(|parent| element_name(source, parent) != Some("select"))
            }
        },
        Some("input") => matches!(kind.as_deref(), Some("submit" | "image")),
        _ => false,
    }
}

/// Whether `node` is an `<input>` that blocks implicit submission.
fn blocks_implicit_submission(source: &HTMLDocument, node: NodeID) -> bool {
    element_name(source, node) == Some("input")
        && matches!(
            attribute(source, node, "type")
                .unwrap_or_default()
                .to_ascii_lowercase()
                .as_str(),
            "" | "text"
                | "search"
                | "email"
                | "url"
                | "tel"
                | "password"
                | "date"
                | "month"
                | "week"
                | "time"
                | "datetime-local"
                | "number"
        )
}

/// Whether a form control is disabled by its own `disabled` attribute or by
/// a disabled ancestor `<fieldset>`.
pub(crate) fn is_disabled(source: &HTMLDocument, node: NodeID) -> bool {
    if matches!(
        element_name(source, node),
        Some("button" | "input" | "select" | "textarea" | "fieldset")
    ) && attribute(source, node, "disabled").is_some()
    {
        return true;
    }
    let mut current = source.get_node(node).and_then(|entry| entry.get_parent());
    while let Some(ancestor) = current {
        if element_name(source, ancestor) == Some("fieldset")
            && attribute(source, ancestor, "disabled").is_some()
        {
            return true;
        }
        current = source
            .get_node(ancestor)
            .and_then(|entry| entry.get_parent());
    }
    false
}

fn has_ancestor_named(source: &HTMLDocument, node: NodeID, name: &str) -> bool {
    let mut current = source.get_node(node).and_then(|entry| entry.get_parent());
    while let Some(ancestor) = current {
        if element_name(source, ancestor) == Some(name) {
            return true;
        }
        current = source
            .get_node(ancestor)
            .and_then(|entry| entry.get_parent());
    }
    false
}

fn base_target(source: &HTMLDocument) -> Option<String> {
    source
        .get_nodes()
        .iter()
        .enumerate()
        .map(|(index, _)| NodeID::new(index))
        .find(|node| {
            element_name(source, *node) == Some("base")
                && attribute(source, *node, "target").is_some()
                && is_connected(source, *node)
        })
        .and_then(|node| attribute(source, node, "target"))
}

fn is_connected(source: &HTMLDocument, node: NodeID) -> bool {
    let mut current = node;
    loop {
        if current == *source.get_root() {
            return true;
        }
        match source
            .get_node(current)
            .and_then(|entry| entry.get_parent())
        {
            Some(parent) => current = parent,
            None => return false,
        }
    }
}

fn is_listed(name: &str) -> bool {
    matches!(
        name,
        "button" | "fieldset" | "input" | "object" | "output" | "select" | "textarea"
    )
}

fn element_name(source: &HTMLDocument, node: NodeID) -> Option<&str> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urlencoded_uses_plus_for_spaces_and_the_given_encoding() {
        let entries = vec![
            ("q".to_owned(), "café au lait".to_owned()),
            ("x".to_owned(), "a&b=c*-._~".to_owned()),
        ];
        assert_eq!(
            urlencoded(&entries, encoding_rs::WINDOWS_1252),
            "q=caf%E9+au+lait&x=a%26b%3Dc*-._%7E"
        );
        assert_eq!(
            urlencoded(&entries, encoding_rs::UTF_8),
            "q=caf%C3%A9+au+lait&x=a%26b%3Dc*-._%7E"
        );
    }

    #[test]
    fn urlencoded_normalizes_newlines_and_escapes_unmappable_characters() {
        let entries = vec![("t".to_owned(), "a\nb\rc ☃".to_owned())];
        assert_eq!(
            urlencoded(&entries, encoding_rs::WINDOWS_1252),
            "t=a%0D%0Ab%0D%0Ac+%26%239731%3B"
        );
    }
}
