use css::{
    AnimationEventKind, AnimationRegistry, PreparedStyles, SelectorState, StyleContext,
    parse_stylesheet, style_document_at,
};
use html::{HTMLDocument, NodeID, parse_raw_html};
use std::time::Duration;

const KEYFRAMES: &str = "@keyframes grow { from { width: 0px } to { width: 100px } }";

fn secs(seconds: f64) -> Duration {
    Duration::from_secs_f64(seconds)
}

fn width_at(css: &str, time: f64) -> String {
    let document = parse_raw_html("<div id='a'></div>");
    let styles = style_document_at(
        &document,
        &[parse_stylesheet(&format!("{KEYFRAMES}{css}"))],
        secs(time),
    );
    let node = document.get_element_by_id("a").unwrap();
    styles
        .value_for(node, "width")
        .unwrap_or("unanimated")
        .to_owned()
}

/// Styles and records one frame, returning the width and the events.
fn frame(
    prepared: &PreparedStyles,
    document: &HTMLDocument,
    registry: &mut AnimationRegistry,
    time: f64,
) -> (Option<String>, Vec<(AnimationEventKind, f64)>) {
    let styles =
        prepared.style_with_animations(document, SelectorState::default(), secs(time), registry);
    let events = registry.update(&styles, secs(time));
    let node = document.get_element_by_id("a").unwrap();
    (
        styles.value_for(node, "width").map(str::to_owned),
        events
            .iter()
            .map(|event| (event.kind, event.elapsed_time))
            .collect(),
    )
}

fn prepared(css: &str) -> PreparedStyles {
    PreparedStyles::new(
        &[parse_stylesheet(&format!("{KEYFRAMES}{css}"))],
        StyleContext::default(),
    )
}

#[test]
fn duration_changes_sampled_progress() {
    assert_eq!(width_at("#a{animation:grow 10s linear}", 5.0), "50px");
    assert_eq!(width_at("#a{animation:grow 2s linear}", 1.0), "50px");
    assert_eq!(width_at("#a{animation:grow 4s linear}", 1.0), "25px");
}

#[test]
fn negative_delay_starts_partway_and_positive_delay_waits() {
    assert_eq!(width_at("#a{animation:grow 10s linear -5s}", 0.0), "50px");
    assert_eq!(width_at("#a{animation:grow 10s linear -5s}", 2.0), "70px");
    // Before the delay, without backwards fill, the element is unanimated.
    assert_eq!(
        width_at("#a{animation:grow 10s linear 5s}", 1.0),
        "unanimated"
    );
    assert_eq!(
        width_at("#a{animation:grow 10s linear 5s backwards}", 1.0),
        "0px"
    );
    assert_eq!(width_at("#a{animation:grow 10s linear 5s}", 10.0), "50px");
}

#[test]
fn timing_functions_shape_mid_progress() {
    let at = |timing: &str| width_at(&format!("#a{{animation:grow 10s {timing} -5s}}"), 0.0);
    assert_eq!(at("linear"), "50px");
    assert_eq!(at("step-start"), "100px");
    assert_eq!(at("step-end"), "0px");
    assert_eq!(at("steps(4, end)"), "50px");
    assert_eq!(at("steps(2, start)"), "100px");
    let ease_in = at("ease-in");
    let ease_out = at("ease-out");
    assert_ne!(ease_in, "50px");
    assert_ne!(ease_out, "50px");
    assert_ne!(ease_in, ease_out);
    assert_eq!(at("ease-in-out"), "50px");
    assert_ne!(at("cubic-bezier(0, 1, 0.5, 1)"), "50px");
    assert_ne!(at("ease"), "50px");
}

#[test]
fn per_keyframe_timing_function_overrides_the_elements() {
    let css = "@keyframes eased { from { width: 0px; animation-timing-function: step-end } to { width: 100px } }\
               #a{animation:eased 10s linear -5s}";
    assert_eq!(width_at(css, 0.0), "0px");
}

#[test]
fn iteration_direction_and_fill_mode() {
    assert_eq!(width_at("#a{animation:grow 10s linear 2}", 15.0), "50px");
    assert_eq!(
        width_at("#a{animation:grow 10s linear 2 alternate}", 15.0),
        "50px"
    );
    assert_eq!(
        width_at("#a{animation:grow 10s linear 2 alternate}", 12.0),
        "80px"
    );
    assert_eq!(
        width_at("#a{animation:grow 10s linear reverse}", 2.0),
        "80px"
    );
    assert_eq!(
        width_at("#a{animation:grow 10s linear forwards}", 30.0),
        "100px"
    );
    assert_eq!(
        width_at("#a{animation:grow 10s linear}", 30.0),
        "unanimated"
    );
}

#[test]
fn animations_start_when_first_applied_to_an_element() {
    let document = parse_raw_html("<div id='a'></div>");
    let prepared = prepared("#a[data-go]{animation:grow 10s linear}");
    let mut registry = AnimationRegistry::new();
    let (_, events) = frame(&prepared, &document, &mut registry, 0.0);
    assert!(events.is_empty());

    // The animation begins at t = 20s, when the attribute appears.
    let mut document = document;
    let node = document.get_element_by_id("a").unwrap();
    document.set_attribute(node, "data-go", "").unwrap();
    let (width, events) = frame(&prepared, &document, &mut registry, 20.0);
    assert_eq!(width.as_deref(), Some("0px"));
    assert_eq!(events, [(AnimationEventKind::Start, 0.0)]);
    let (width, _) = frame(&prepared, &document, &mut registry, 25.0);
    assert_eq!(width.as_deref(), Some("50px"));
    let infos = registry.animations_for(node);
    assert_eq!(infos.len(), 1);
    assert_eq!(infos[0].name, "grow");
    assert_eq!(infos[0].start_time, 20.0);
    assert_eq!(infos[0].current_time, 5.0);
}

#[test]
fn paused_animations_hold_and_resume_from_the_held_time() {
    let mut document = parse_raw_html("<div id='a' class='run'></div>");
    let prepared = prepared("#a{animation:grow 10s linear}#a.hold{animation-play-state:paused}");
    let node = document.get_element_by_id("a").unwrap();
    let mut registry = AnimationRegistry::new();
    frame(&prepared, &document, &mut registry, 0.0);
    let (width, _) = frame(&prepared, &document, &mut registry, 4.0);
    assert_eq!(width.as_deref(), Some("40px"));

    document.set_attribute(node, "class", "hold").unwrap();
    let (width, _) = frame(&prepared, &document, &mut registry, 4.0);
    assert_eq!(width.as_deref(), Some("40px"));
    let (width, _) = frame(&prepared, &document, &mut registry, 9.0);
    assert_eq!(width.as_deref(), Some("40px"));
    assert!(registry.animations_for(node)[0].paused);

    document.set_attribute(node, "class", "run").unwrap();
    let (width, _) = frame(&prepared, &document, &mut registry, 20.0);
    assert_eq!(width.as_deref(), Some("40px"));
    let (width, _) = frame(&prepared, &document, &mut registry, 23.0);
    assert_eq!(width.as_deref(), Some("70px"));
}

#[test]
fn start_iteration_end_events_fire_in_order() {
    let document = parse_raw_html("<div id='a'></div>");
    let prepared = prepared("#a{animation:grow 2s linear 1s 3}");
    let mut registry = AnimationRegistry::new();
    let mut all = Vec::new();
    for time in [0.0, 0.5, 1.5, 3.5, 5.5, 6.9, 7.5, 9.0] {
        let (_, events) = frame(&prepared, &document, &mut registry, time);
        all.extend(events);
    }
    assert_eq!(
        all,
        [
            (AnimationEventKind::Start, 0.0),
            (AnimationEventKind::Iteration, 2.0),
            (AnimationEventKind::Iteration, 4.0),
            (AnimationEventKind::End, 6.0),
        ]
    );
}

#[test]
fn negative_delay_reports_elapsed_time_at_start() {
    let document = parse_raw_html("<div id='a'></div>");
    let prepared = prepared("#a{animation:grow 10s linear -3s}");
    let mut registry = AnimationRegistry::new();
    let (_, events) = frame(&prepared, &document, &mut registry, 0.0);
    assert_eq!(events, [(AnimationEventKind::Start, 3.0)]);
}

#[test]
fn removing_a_running_animation_cancels_it_but_a_finished_one_does_not() {
    let mut document = parse_raw_html("<div id='a' class='on'></div><div id='b' class='on'></div>");
    let prepared = prepared("#a.on{animation:grow 10s linear}#b.on{animation:grow 1s linear}");
    let a = document.get_element_by_id("a").unwrap();
    let b = document.get_element_by_id("b").unwrap();
    let mut registry = AnimationRegistry::new();
    let styles =
        prepared.style_with_animations(&document, SelectorState::default(), secs(0.0), &registry);
    registry.update(&styles, secs(0.0));
    let styles =
        prepared.style_with_animations(&document, SelectorState::default(), secs(3.0), &registry);
    registry.update(&styles, secs(3.0));

    document.set_attribute(a, "class", "").unwrap();
    document.set_attribute(b, "class", "").unwrap();
    let styles =
        prepared.style_with_animations(&document, SelectorState::default(), secs(4.0), &registry);
    let events = registry.update(&styles, secs(4.0));
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].node, a);
    assert_eq!(events[0].kind, AnimationEventKind::Cancel);
    assert_eq!(events[0].animation_name, "grow");
    assert_eq!(events[0].elapsed_time, 3.0);
    assert_eq!(events[0].kind.event_type(), "animationcancel");
    assert_eq!(events[0].pseudo_element, "");
    assert!(registry.animations_for(a).is_empty());
    let _: NodeID = b;
}
