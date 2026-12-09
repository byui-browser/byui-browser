use std::sync::Arc;

use html::parse_raw_html;
use js::{Realm, Value};
use net::Url;
use webapis::{Document, register_document_with_location, register_location_with_navigation};

fn evaluate(markup: &str, script: &str) {
    let mut realm = Realm::new();
    let location = register_location_with_navigation(
        &mut realm,
        Url::parse("https://example.test/form").unwrap(),
        Arc::new(|_, _| {}),
    )
    .unwrap();
    webapis::register_window(&mut realm).unwrap();
    register_document_with_location(
        &mut realm,
        Document::from_html_document(&parse_raw_html(markup)),
        location,
    )
    .unwrap();
    assert_eq!(realm.evaluate_script(script), Ok(Value::Boolean(true)));
}

#[test]
fn request_submit_uses_submitter_identity_and_a_typed_bubbling_event() {
    evaluate(
        "<form id='f' action='/destination'></form><button id='b' form='f' type='unknown'>Go</button>",
        r#"
        var form = document.getElementById("f");
        var button = document.getElementById("b");
        var seen = false;
        document.addEventListener("submit", function(event) {
            event.submitter = null;
            seen = event instanceof SubmitEvent && event.submitter === button
                && event.isTrusted && event.target === form && event.bubbles && event.cancelable;
            event.preventDefault();
            seen = seen && event.defaultPrevented;
        });
        form.requestSubmit(button) === undefined && seen
        "#,
    );
}

#[test]
fn request_submit_handles_null_and_passes_current_values_to_validation() {
    evaluate(
        "<form id='f'><input id='i' required></form>",
        r#"
        var form = document.getElementById("f");
        var input = document.getElementById("i");
        var invalid = 0;
        var submitted = 0;
        input.addEventListener("invalid", function() {
            invalid++;
            form.requestSubmit();
        });
        form.addEventListener("submit", function(event) {
            if (event.submitter === null) submitted++;
            form.requestSubmit();
        });
        form.requestSubmit();
        input.value = "edited";
        form.requestSubmit(null);
        form.requestSubmit(undefined);
        invalid === 1 && submitted === 2
        "#,
    );
}

#[test]
fn request_submit_checks_form_and_submitter_no_validate_attributes() {
    evaluate(
        "<form id='f'><input required><input id='image' type='image' formnovalidate></form>",
        r#"
        var form = document.getElementById("f");
        var image = document.getElementById("image");
        var seen = [];
        form.addEventListener("submit", function(event) { seen.push(event.submitter); });
        form.requestSubmit();
        form.requestSubmit(image);
        form.setAttribute("novalidate", "false");
        form.requestSubmit();
        seen.length === 2 && seen[0] === image && seen[1] === null
        "#,
    );
}

#[test]
fn request_submit_validates_live_selection_and_the_first_legend() {
    evaluate(
        concat!(
            "<form id='f'><fieldset disabled>",
            "<legend><input id='enabled' required></legend><input required></fieldset>",
            "<select id='select' required><option value='' selected>Choose</option>",
            "<optgroup label='Choices'><option value='yes'>Yes</option></optgroup></select></form>",
        ),
        r#"
        var form = document.getElementById("f");
        var input = document.getElementById("enabled");
        var select = document.getElementById("select");
        var missingInput = 0;
        var missingSelection = 0;
        var submitted = 0;
        input.addEventListener("invalid", function() { missingInput++; });
        select.addEventListener("invalid", function() { missingSelection++; });
        form.addEventListener("submit", function() { submitted++; });
        form.requestSubmit();
        input.value = "edited";
        select.selectedIndex = 1;
        form.requestSubmit();
        missingInput === 1 && missingSelection === 1 && submitted === 1
        "#,
    );
}

#[test]
fn request_submit_rejects_spoofed_non_submit_and_unowned_elements() {
    evaluate(
        concat!(
            "<span id='duplicate'></span>",
            "<form id='f'><button id='valid'></button><button id='command' command='--open'></button></form>",
            "<form id='other'><button id='wrong'></button></form>",
            "<button id='blocked' form='duplicate'></button>",
        ),
        r#"
        var form = document.getElementById("f");
        function errorName(target, value) {
            try { target.requestSubmit(value); } catch (error) { return error.name; }
            return "";
        }
        var valid = document.getElementById("valid");
        var fake = {__nodeId: valid.__nodeId};
        var otherDocument = new Document();
        var foreign = otherDocument.createElement("button");
        form.setAttribute("id", "duplicate");
        errorName(form, fake) === "TypeError"
            && errorName(form, document.getElementById("command")) === "TypeError"
            && errorName(form, document.getElementById("wrong")) === "NotFoundError"
            && errorName(form, foreign) === "NotFoundError"
            && errorName(form, document.getElementById("blocked")) === "NotFoundError"
        "#,
    );
}

#[test]
fn request_submit_validates_arguments_before_ignoring_detached_forms() {
    evaluate(
        "<form id='f'><input id='i' required></form>",
        r#"
        var form = document.getElementById("f");
        var input = document.getElementById("i");
        var events = 0;
        var wrongType = false;
        form.addEventListener("submit", function() { events++; });
        input.addEventListener("invalid", function() { events++; });
        form.remove();
        form.requestSubmit();
        try { form.requestSubmit(input); } catch (error) { wrongType = error.name === "TypeError"; }
        events === 0 && wrongType
        "#,
    );
}

#[test]
fn constructed_submit_events_default_to_null_and_are_untrusted() {
    evaluate(
        "<input id='i'>",
        r#"
        var input = document.getElementById("i");
        var event = new SubmitEvent("submit", {submitter: input, bubbles: true});
        var defaultEvent = new SubmitEvent("submit");
        event instanceof SubmitEvent && event.submitter === input && event.bubbles
            && !event.isTrusted && defaultEvent.submitter === null && !defaultEvent.cancelable
        "#,
    );
}

#[test]
fn submit_event_cannot_be_redispatched_while_firing_and_loses_trust_afterward() {
    evaluate(
        "<form id='f' action='/destination'></form>",
        r#"
        var form = document.getElementById("f");
        var saved = null;
        var rejected = false;
        var trusted = [];
        form.addEventListener("submit", function(event) {
            trusted.push(event.isTrusted);
            if (saved === null) {
                saved = event;
                try { form.dispatchEvent(event); } catch (error) {
                    rejected = error.name === "InvalidStateError";
                }
            }
        });
        form.requestSubmit();
        form.dispatchEvent(saved);
        rejected && trusted.length === 2 && trusted[0] === true && trusted[1] === false
        "#,
    );
}
