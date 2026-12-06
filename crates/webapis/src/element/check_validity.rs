//! `HTMLFormElement` validity and submission methods, plus the constraint
//! checks represented by the current DOM model.

use std::sync::{Arc, Mutex};

use html::{Attribute, NodeID, NodeKind};
use js::{Object, Value};

use crate::document::Document;
use crate::element::{Element, element_object};
use crate::event::{dispatch_event_at, event_object};

/// Installs `HTMLFormElement.checkValidity()`, `reportValidity()`, and
/// `submit()` on form elements.
///
/// Both methods validate the associated controls, dispatching a non-bubbling
/// `invalid` event at every invalid control before returning the aggregate
/// result. `reportValidity()` has the same observable behavior as
/// `checkValidity()` in this engine because it does not yet have a browser UI
/// validity bubble to display. `submit()` returns `undefined` without
/// dispatching a `submit` event or performing constraint validation. Form
/// navigation is not yet connected to the document's page-loader callback, so
/// this implementation records the method's script-visible behavior without
/// starting a navigation. Other element types do not expose these form-only
/// methods.
pub(super) fn install(object: &Object, element: &Element, document: &Arc<Mutex<Document>>) {
    if element.local_name != "form" {
        return;
    }

    let form = element.node;
    for method in ["checkValidity", "reportValidity"] {
        let document = Arc::clone(document);
        object.set_method(method, Arc::new(move |_| validate_form(&document, form)));
    }
    object.set_method("submit", Arc::new(|_| Ok(Value::Undefined)));
}

fn validate_form(document: &Arc<Mutex<Document>>, form: NodeID) -> js::JsResult<Value> {
    let (snapshot, invalid) = {
        let document = document.lock().unwrap();
        let invalid = invalid_controls(&document, form);
        (document.clone(), invalid)
    };

    for node in &invalid {
        let Some(control) = snapshot.element_snapshot(*node) else {
            continue;
        };
        let target = snapshot
            .cached_script_element(*node)
            .unwrap_or_else(|| element_object(control, Arc::clone(document)));
        let event = Value::Object(event_object("invalid".to_owned(), false, true));
        if let Err(error) = dispatch_event_at(
            &snapshot,
            Some(*node),
            &target,
            std::slice::from_ref(&event),
        ) {
            log::warn!("dispatching invalid event failed: {error}");
        }
    }

    Ok(Value::Boolean(invalid.is_empty()))
}

/// Runs constraint validation for one form-associated input and dispatches its
/// `invalid` event when the control is invalid.
pub(super) fn validate_input(
    document: &Arc<Mutex<Document>>,
    input: NodeID,
) -> js::JsResult<Value> {
    let (snapshot, invalid) = {
        let mut document = document.lock().unwrap();
        let value = document.input_value(input);
        let snapshot = document.clone();
        let invalid = snapshot.html_document().is_some_and(|source| {
            is_invalid_control(
                source,
                input,
                &[input],
                value.as_deref(),
                snapshot.input_custom_validity(input).is_some(),
            )
        });
        (snapshot, invalid)
    };

    if invalid {
        let Some(control) = snapshot.element_snapshot(input) else {
            return Ok(Value::Boolean(false));
        };
        let target = snapshot
            .cached_script_element(input)
            .unwrap_or_else(|| element_object(control, Arc::clone(document)));
        let event = Value::Object(event_object("invalid".to_owned(), false, true));
        if let Err(error) = dispatch_event_at(&snapshot, Some(input), &target, &[event]) {
            log::warn!("dispatching invalid event failed: {error}");
        }
    }

    Ok(Value::Boolean(!invalid))
}

fn invalid_controls(document: &Document, form: NodeID) -> Vec<NodeID> {
    let Some(source) = document.html_document() else {
        return Vec::new();
    };
    let Some(form_element) = source
        .get_node(form)
        .and_then(|node| match node.get_kind() {
            NodeKind::Element(element) => Some(element),
            _ => None,
        })
    else {
        return Vec::new();
    };

    let form_id = attribute(form_element.get_attributes(), "id");
    let mut controls = Vec::new();
    collect_controls(
        source,
        *source.get_root(),
        form,
        form_id.as_deref(),
        &mut controls,
    );

    controls
        .iter()
        .copied()
        .filter(|node| {
            is_invalid_control(
                source,
                *node,
                &controls,
                None,
                document.input_custom_validity(*node).is_some(),
            )
        })
        .collect()
}

fn collect_controls(
    source: &html::HTMLDocument,
    node: NodeID,
    form: NodeID,
    form_id: Option<&str>,
    controls: &mut Vec<NodeID>,
) {
    let Some(entry) = source.get_node(node) else {
        return;
    };
    if let NodeKind::Element(element) = entry.get_kind() {
        let listed = matches!(
            element.get_name().as_str(),
            "button" | "fieldset" | "input" | "object" | "output" | "select" | "textarea"
        );
        let has_form_owner = element
            .get_attributes()
            .iter()
            .find(|attribute| attribute.get_name() == "form")
            .map_or(form == nearest_form(source, node), |attribute| {
                form_id.is_some_and(|id| attribute.get_value() == id)
            });
        if listed && has_form_owner {
            controls.push(node);
        }
    }
    for child in entry.get_children() {
        collect_controls(source, *child, form, form_id, controls);
    }
}

fn nearest_form(source: &html::HTMLDocument, node: NodeID) -> NodeID {
    let mut current = source.get_node(node).and_then(|entry| entry.get_parent());
    while let Some(candidate) = current {
        if source
            .get_node(candidate)
            .is_some_and(|entry| matches!(entry.get_kind(), NodeKind::Element(element) if element.get_name() == "form"))
        {
            return candidate;
        }
        current = source
            .get_node(candidate)
            .and_then(|entry| entry.get_parent());
    }
    NodeID::new(usize::MAX)
}

fn is_invalid_control(
    source: &html::HTMLDocument,
    node: NodeID,
    controls: &[NodeID],
    current_value: Option<&str>,
    custom_error: bool,
) -> bool {
    let Some(entry) = source.get_node(node) else {
        return false;
    };
    let NodeKind::Element(element) = entry.get_kind() else {
        return false;
    };
    let name = element.get_name().as_str();
    if !matches!(name, "input" | "select" | "textarea")
        || is_barred(element)
        || is_disabled(source, node)
    {
        return false;
    }
    if custom_error {
        return true;
    }

    let value = current_value
        .map(str::to_owned)
        .unwrap_or_else(|| control_value(source, node, element));
    let required = has_attribute(element.get_attributes(), "required");
    if required && is_required_missing(source, element, &value, node, controls) {
        return true;
    }
    if value.is_empty() {
        return false;
    }

    let input_type = attribute(element.get_attributes(), "type")
        .unwrap_or_else(|| "text".to_owned())
        .to_ascii_lowercase();
    if name == "input" {
        if matches!(input_type.as_str(), "email") && !valid_email(&value) {
            return true;
        }
        if input_type == "url" && !valid_url(&value) {
            return true;
        }
        if matches!(input_type.as_str(), "number" | "range") && value.parse::<f64>().is_err() {
            return true;
        }
        if pattern_mismatch(
            element,
            &input_type,
            &value,
            has_attribute(element.get_attributes(), "multiple"),
        ) {
            return true;
        }
        if matches!(input_type.as_str(), "number" | "range") && step_mismatch(element, &value) {
            return true;
        }
    }

    let length = value.encode_utf16().count();
    if attribute(element.get_attributes(), "minlength")
        .and_then(|value| value.parse::<usize>().ok())
        .is_some_and(|minimum| length < minimum)
        || attribute(element.get_attributes(), "maxlength")
            .and_then(|value| value.parse::<usize>().ok())
            .is_some_and(|maximum| length > maximum)
    {
        return true;
    }

    if name == "input" && matches!(input_type.as_str(), "number" | "range") {
        let number = value
            .parse::<f64>()
            .ok()
            .filter(|number| number.is_finite());
        return attribute(element.get_attributes(), "min")
            .and_then(|minimum| parse_finite_number(&minimum))
            .zip(number)
            .is_some_and(|(minimum, number)| number < minimum)
            || attribute(element.get_attributes(), "max")
                .and_then(|maximum| parse_finite_number(&maximum))
                .zip(number)
                .is_some_and(|(maximum, number)| number > maximum);
    }

    false
}

/// Parses a numeric constraint attribute according to the HTML floating-point
/// fallback rule: malformed and non-finite values do not impose a constraint.
fn parse_finite_number(value: &str) -> Option<f64> {
    value
        .parse::<f64>()
        .ok()
        .filter(|number| number.is_finite())
}

fn pattern_mismatch(
    element: &html::ElementData,
    input_type: &str,
    value: &str,
    multiple: bool,
) -> bool {
    if !matches!(
        input_type,
        "email" | "password" | "search" | "tel" | "text" | "url"
    ) {
        return false;
    }
    let Some(pattern) = attribute(element.get_attributes(), "pattern") else {
        return false;
    };
    let matches = |candidate: &str| js::matches_regexp_pattern(&pattern, candidate).unwrap_or(true);
    if input_type == "email" && multiple {
        value.split(',').map(str::trim).any(|part| !matches(part))
    } else {
        !matches(value)
    }
}

/// Returns whether a numeric input value violates its allowed step.
///
/// The supported numeric states use a default step of one. An ASCII
/// case-insensitive `any` step disables this constraint; invalid, zero, or
/// negative step values use the default step, matching the HTML Standard.
fn step_mismatch(element: &html::ElementData, value: &str) -> bool {
    let Some(value) = value.parse::<f64>().ok().filter(|value| value.is_finite()) else {
        return false;
    };

    let step = match attribute(element.get_attributes(), "step") {
        Some(step) if step.eq_ignore_ascii_case("any") => return false,
        Some(step) => step
            .parse::<f64>()
            .ok()
            .filter(|step| step.is_finite() && *step > 0.0)
            .unwrap_or(1.0),
        None => 1.0,
    };
    let base = attribute(element.get_attributes(), "min")
        .or_else(|| attribute(element.get_attributes(), "value"))
        .and_then(|base| base.parse::<f64>().ok())
        .filter(|base| base.is_finite())
        .unwrap_or(0.0);
    let quotient = (value - base) / step;
    let nearest = quotient.round();
    (quotient - nearest).abs() > f64::EPSILON * 16.0 * quotient.abs().max(1.0)
}

fn is_required_missing(
    source: &html::HTMLDocument,
    element: &html::ElementData,
    value: &str,
    node: NodeID,
    controls: &[NodeID],
) -> bool {
    let name = element.get_name().as_str();
    if name == "input" {
        let input_type = attribute(element.get_attributes(), "type")
            .unwrap_or_else(|| "text".to_owned())
            .to_ascii_lowercase();
        if matches!(input_type.as_str(), "checkbox" | "radio") {
            let group = attribute(element.get_attributes(), "name");
            return !controls.iter().any(|candidate| {
                *candidate != node
                    && source.get_node(*candidate).is_some_and(|entry| {
                        matches!(entry.get_kind(), NodeKind::Element(other)
                            if other.get_name() == "input"
                                && attribute(other.get_attributes(), "type")
                                    .is_some_and(|kind| kind.eq_ignore_ascii_case(&input_type))
                                && attribute(other.get_attributes(), "name") == group
                                && has_attribute(other.get_attributes(), "checked"))
                    })
            }) && !has_attribute(element.get_attributes(), "checked");
        }
    }
    value.is_empty()
}

fn control_value(source: &html::HTMLDocument, node: NodeID, element: &html::ElementData) -> String {
    match element.get_name().as_str() {
        "textarea" => source.text_content(node).unwrap_or_default(),
        "select" => selected_value(source, node),
        _ => attribute(element.get_attributes(), "value").unwrap_or_default(),
    }
}

fn selected_value(source: &html::HTMLDocument, select: NodeID) -> String {
    let Some(node) = source.get_node(select) else {
        return String::new();
    };
    for child in node.get_children() {
        let Some(option) = source.get_node(*child) else {
            continue;
        };
        if let NodeKind::Element(element) = option.get_kind()
            && element.get_name() == "option"
            && has_attribute(element.get_attributes(), "selected")
        {
            return attribute(element.get_attributes(), "value")
                .or_else(|| source.text_content(*child))
                .unwrap_or_default();
        }
    }
    String::new()
}

fn is_disabled(source: &html::HTMLDocument, node: NodeID) -> bool {
    let mut current = Some(node);
    while let Some(candidate) = current {
        if source.get_node(candidate).is_some_and(|entry| {
            matches!(entry.get_kind(), NodeKind::Element(element)
                if has_attribute(element.get_attributes(), "disabled")
                    && (candidate == node || element.get_name() == "fieldset"))
        }) {
            return true;
        }
        current = source
            .get_node(candidate)
            .and_then(|entry| entry.get_parent());
    }
    false
}

fn is_barred(element: &html::ElementData) -> bool {
    if element.get_name() != "input" {
        return false;
    }
    matches!(
        attribute(element.get_attributes(), "type")
            .as_deref()
            .unwrap_or("text")
            .to_ascii_lowercase()
            .as_str(),
        "hidden" | "button" | "reset" | "submit" | "image"
    )
}

fn valid_email(value: &str) -> bool {
    value.split(',').all(|part| {
        let part = part.trim();
        let Some((local, domain)) = part.split_once('@') else {
            return false;
        };
        !local.is_empty()
            && domain.contains('.')
            && !domain.starts_with('.')
            && !domain.ends_with('.')
    })
}

fn valid_url(value: &str) -> bool {
    let Some((scheme, rest)) = value.split_once("://") else {
        return false;
    };
    !scheme.is_empty() && !rest.is_empty() && !value.chars().any(char::is_whitespace)
}

fn attribute(attributes: &[Attribute], name: &str) -> Option<String> {
    attributes
        .iter()
        .find(|attribute| attribute.get_name() == name)
        .map(|attribute| attribute.get_value().clone())
}

fn has_attribute(attributes: &[Attribute], name: &str) -> bool {
    attributes
        .iter()
        .any(|attribute| attribute.get_name() == name)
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

    #[test]
    fn check_validity_reports_required_controls() {
        let realm = realm_with("<form id='form'><input id='name' required></form>");
        assert_eq!(
            realm.evaluate_script("document.getElementById('form').checkValidity()"),
            Ok(Value::Boolean(false))
        );
    }

    #[test]
    fn check_validity_ignores_disabled_and_barred_controls() {
        let realm = realm_with(
            "<form id='form'><input required disabled><input type='hidden' required></form>",
        );
        assert_eq!(
            realm.evaluate_script("document.getElementById('form').checkValidity()"),
            Ok(Value::Boolean(true))
        );
    }

    #[test]
    fn validity_methods_dispatch_invalid_on_each_invalid_control() {
        let realm =
            realm_with("<form id='form'><input id='a' required><input id='b' required></form>");
        assert_eq!(
            realm.evaluate_script(
                "var count = 0; var same = true; var a = document.getElementById('a'); var b = document.getElementById('b'); a.addEventListener('invalid', function(event) { count++; same = same && event.target === a && event.bubbles === false && event.cancelable === true; }); b.addEventListener('invalid', function(event) { count++; same = same && event.target === b && event.bubbles === false && event.cancelable === true; }); document.getElementById('form').reportValidity(); count + ':' + same",
            ),
            Ok(Value::String("2:true".to_owned()))
        );
    }

    #[test]
    fn report_validity_returns_true_without_invalid_controls() {
        let realm = realm_with("<form id='form'><input value='ok'></form>");
        assert_eq!(
            realm.evaluate_script("document.getElementById('form').reportValidity()"),
            Ok(Value::Boolean(true))
        );
    }

    #[test]
    fn report_validity_stays_false_when_invalid_event_is_canceled() {
        let realm = realm_with("<form id='form'><input id='input' required></form>");
        assert_eq!(
            realm.evaluate_script(
                "var input = document.getElementById('input'); input.addEventListener('invalid', function(event) { event.preventDefault(); }); document.getElementById('form').reportValidity()",
            ),
            Ok(Value::Boolean(false))
        );
    }

    #[test]
    fn submit_returns_undefined_without_validation_or_submit_event() {
        let realm = realm_with(
            "<form id='form'><input id='input' required><button type='submit'>Send</button></form>",
        );
        assert_eq!(
            realm.evaluate_script(
                "var invalid = 0; var submitted = 0; var input = document.getElementById('input'); var form = document.getElementById('form'); input.addEventListener('invalid', function() { invalid++; }); form.addEventListener('submit', function() { submitted++; }); var result = form.submit(); result === undefined && invalid === 0 && submitted === 0",
            ),
            Ok(Value::Boolean(true))
        );
    }
}
