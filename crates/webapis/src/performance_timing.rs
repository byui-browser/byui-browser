//! The legacy Navigation Timing Level 1 `performance.timing` and
//! `performance.navigation` objects.
//!
//! Pages still read them, for example `performance.timing.navigationStart`
//! in Google Search's loading code. Every network-phase attribute
//! (`navigationStart` through `responseEnd`) reports the document's time
//! origin in whole milliseconds since the Unix epoch, because the browser
//! does not hand per-phase network timings to the page. Document-lifecycle
//! attributes (`domLoading` through `loadEventEnd`) and
//! `secureConnectionStart` are `0`, the value the specification uses for
//! events that have not happened, and are not updated later. `navigation`
//! always reports a normal navigation (`type` 0) without redirects.
//!
//! `performance.interactionCount` is a constant `0`: discrete user
//! interactions are not tallied.

use js::{Object, Value};

/// Network-phase attributes, all reported as the time origin.
const NETWORK_PHASES: [&str; 11] = [
    "navigationStart",
    "fetchStart",
    "domainLookupStart",
    "domainLookupEnd",
    "connectStart",
    "connectEnd",
    "requestStart",
    "responseStart",
    "responseEnd",
    "redirectStart",
    "redirectEnd",
];

/// Lifecycle attributes, reported as `0`.
const LIFECYCLE_PHASES: [&str; 10] = [
    "unloadEventStart",
    "unloadEventEnd",
    "secureConnectionStart",
    "domLoading",
    "domInteractive",
    "domContentLoadedEventStart",
    "domContentLoadedEventEnd",
    "domComplete",
    "loadEventStart",
    "loadEventEnd",
];

/// Adds `timing` and `navigation` to the `performance` object, given the
/// time origin in milliseconds since the Unix epoch.
pub(crate) fn install(performance: &Object, time_origin_ms: f64) {
    let timing = Object::new();
    let origin = time_origin_ms.floor();
    for name in NETWORK_PHASES {
        // Redirect times are 0 when there was no redirect.
        let value = if name.starts_with("redirect") {
            0.0
        } else {
            origin
        };
        timing.set_read_only(name, Value::Number(value));
    }
    for name in LIFECYCLE_PHASES {
        timing.set_read_only(name, Value::Number(0.0));
    }
    performance.set_read_only("timing", Value::Object(timing));
    let navigation = Object::new();
    navigation.set_read_only("TYPE_NAVIGATE", Value::Number(0.0));
    navigation.set_read_only("TYPE_RELOAD", Value::Number(1.0));
    navigation.set_read_only("TYPE_BACK_FORWARD", Value::Number(2.0));
    navigation.set_read_only("type", Value::Number(0.0));
    navigation.set_read_only("redirectCount", Value::Number(0.0));
    performance.set_read_only("navigation", Value::Object(navigation));
    // Discrete user interactions are not counted, so this stays 0.
    performance.set_read_only("interactionCount", Value::Number(0.0));
}

#[cfg(test)]
mod tests {
    #[test]
    fn timing_reports_the_time_origin_for_network_phases() {
        let mut realm = js::Realm::new();
        crate::register_window(&mut realm).unwrap();
        let result = realm
            .evaluate_script(
                "var t = performance.timing;\
                 [t.navigationStart === Math.floor(performance.timeOrigin),\
                  t.responseStart === t.navigationStart, t.redirectStart, t.loadEventEnd,\
                  performance.navigation.type].join()",
            )
            .unwrap();
        assert_eq!(result, js::Value::String("true,true,0,0,0".into()));
    }
}
