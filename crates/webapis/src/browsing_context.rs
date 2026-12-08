//! `Window` members that describe its browsing context: `window`, `self`,
//! `frames`, `top`, `parent`, `opener`, `frameElement`, `length`, and
//! `closed`, plus their global aliases.
//!
//! Limitation: this runtime models a single top-level browsing context with
//! no nested frames and no auxiliary windows, so `top`, `parent`, `frames`,
//! `self`, and `window` are all the Window itself, `length` is 0, and
//! `opener` and `frameElement` are `null`. Assigning `top.location` therefore
//! navigates the current page, matching a top-level document.

use js::{JsResult, Object, Realm, Value};

/// Installs the browsing context members on `window` and the global
/// aliases `top`, `parent`, `frames`, and `opener` in `realm`.
pub(crate) fn install(realm: &mut Realm, window: &Object) -> JsResult<()> {
    for name in ["window", "self", "frames", "top", "parent"] {
        window.set_read_only(name, Value::Object(window.clone()));
    }
    // `opener` is replaceable: scripts may assign it (for example to `null`).
    window.set("opener", Value::Null);
    window.set_read_only("frameElement", Value::Null);
    window.set_read_only("length", Value::Number(0.0));
    window.set_read_only("closed", Value::Boolean(false));
    for name in ["top", "parent", "frames"] {
        realm.register_global_value(name, Value::Object(window.clone()))?;
    }
    realm.register_global_value("opener", Value::Null)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use js::{Realm, Value};

    #[test]
    fn single_browsing_context_aliases_resolve_to_the_window() {
        let mut realm = Realm::new();
        crate::register_window(&mut realm).unwrap();
        assert_eq!(
            realm.evaluate_script(
                "top === window && parent === window && frames === window &&\
                 window.window === window && window.self === window && window.top === window &&\
                 window.opener === null && opener === null && window.length === 0"
            ),
            Ok(Value::Boolean(true))
        );
    }
}
