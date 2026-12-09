//! A script-level subset of the Web Animations API and View Transitions.
//!
//! Provides `document.timeline` (a `DocumentTimeline` whose `currentTime` is
//! milliseconds on the same clock as `performance.now()`),
//! `document.getAnimations()`, `Element.prototype.animate()` and
//! `getAnimations()`, the `Animation`, `KeyframeEffect`, `AnimationTimeline`,
//! `DocumentTimeline`, and `ViewTransition` globals,
//! `document.activeViewTransition` (always `null`), and
//! `document.startViewTransition()`.
//!
//! Limitations:
//! - `Element.animate()` records keyframes and timing and drives playback
//!   state (`playState`, `currentTime`, `finished`, `onfinish`, `cancel()`),
//!   but never changes rendered style; no visual effect is produced.
//! - `getAnimations()` returns only animations created from script. CSS
//!   animations and transitions run by the style engine are not exposed as
//!   `Animation` objects.
//! - `startViewTransition()` runs the update callback and resolves `ready`,
//!   `finished`, and `updateCallbackDone`, but no transition is animated and
//!   `activeViewTransition` stays `null`.
//! - Events passed to `onfinish`/`oncancel` are plain objects, not
//!   `AnimationPlaybackEvent` instances.

use js::{Object, Realm, Value};

/// JavaScript source of the implementation; evaluates to a setup function.
const SOURCE: &str = include_str!("web_animations.js");

/// Installs the document-level members and registers the global interfaces.
///
/// `document` receives `timeline`, `getAnimations()`, `activeViewTransition`
/// and `startViewTransition()`; `Element.prototype` receives `animate()` and
/// `getAnimations()`.
pub(crate) fn register(realm: &mut Realm, document: &Object) -> js::JsResult<()> {
    let Some(Value::Function(element)) = realm.registered_global_value("Element") else {
        return Ok(());
    };
    let Some(Value::Object(prototype)) = element.get_own_property("prototype") else {
        return Ok(());
    };
    let Value::Function(setup) = realm.evaluate_script(SOURCE)? else {
        return Ok(());
    };
    let Value::Object(interfaces) =
        setup.call(&[Value::Object(document.clone()), Value::Object(prototype)])?
    else {
        return Ok(());
    };
    for name in [
        "Animation",
        "KeyframeEffect",
        "AnimationTimeline",
        "DocumentTimeline",
        "ViewTransition",
    ] {
        if let Some(value) = interfaces.get(name) {
            realm.register_global_value(name, value)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use js::{Realm, Value};

    fn realm() -> (Realm, Object) {
        let mut realm = Realm::new();
        let window = crate::register_window_with_url(&mut realm, "https://example.test/").unwrap();
        crate::register_document(&mut realm, crate::Document::new()).unwrap();
        (realm, window)
    }

    use js::Object;

    fn eval(realm: &Realm, source: &str) -> Value {
        realm.evaluate_script(source).unwrap()
    }

    #[test]
    fn timeline_tracks_performance_now() {
        let (realm, _) = realm();
        assert_eq!(
            eval(
                &realm,
                "var a = performance.now(); var t = document.timeline.currentTime; var b = performance.now();\
                 [document.timeline instanceof DocumentTimeline, document.timeline instanceof AnimationTimeline, t >= a && t <= b].join()"
            ),
            Value::String("true,true,true".into())
        );
    }

    #[test]
    fn document_surface_exists() {
        let (realm, _) = realm();
        assert_eq!(
            eval(
                &realm,
                "[Array.isArray(document.getAnimations()), document.activeViewTransition === null,\
                 typeof document.startViewTransition, typeof Animation, typeof KeyframeEffect,\
                 typeof Element.prototype.getAnimations, typeof Element.prototype.animate].join()"
            ),
            Value::String("true,true,function,function,function,function,function".into())
        );
    }

    #[test]
    fn animate_plays_pauses_and_cancels() {
        let (realm, _) = realm();
        let result = eval(
            &realm,
            "var el = document.createElement('div');\
             var a = el.animate([{opacity: 0}, {opacity: 1}], {duration: 1000, id: 'x'});\
             var s1 = a.playState; var n = el.getAnimations().length + ':' + document.getAnimations().length;\
             a.pause(); var s2 = a.playState; a.cancel();\
             [s1, n, s2, a.playState, a.id, el.getAnimations().length].join()",
        );
        assert_eq!(result, Value::String("running,1:1,paused,idle,x,0".into()));
    }

    #[test]
    fn finish_resolves_promise_and_calls_onfinish() {
        let (realm, window) = realm();
        eval(
            &realm,
            "var el = document.createElement('div'); var log = [];\
             var a = el.animate({opacity: [0, 1]}, 100);\
             a.onfinish = function () { log.push('finish'); };\
             a.finished.then(function () { log.push('promise'); });\
             a.finish(); log.push(a.playState);",
        );
        crate::run_window_microtasks(&window).unwrap();
        assert_eq!(
            eval(&realm, "log.join()"),
            Value::String("finish,finished,promise".into())
        );
    }

    #[test]
    fn view_transition_runs_callback() {
        let (realm, _) = realm();
        assert_eq!(
            eval(
                &realm,
                "var ran = 0; var t = document.startViewTransition(function () { ran++; });\
                 ran + ',' + (t.finished instanceof Promise) + ',' + typeof t.skipTransition"
            ),
            Value::String("1,true,function".into())
        );
    }
}
