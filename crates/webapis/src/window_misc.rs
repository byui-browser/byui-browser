//! Window-level miscellany: `window.open()`, `window.close()`,
//! `reportError()`, and the `FontFace` / `FontFaceSet` interfaces behind
//! `document.fonts`.
//!
//! Limitations:
//! - `open(url, target)` navigates the current tab for the `_self`, `_top`
//!   and `_parent` targets (this runtime has one top-level browsing context)
//!   through `location.assign`, and returns `window`. Any other target needs
//!   a host that can create tabs: the host may set the function property
//!   `window.__openWindowHook` to `(url, target, features) => WindowProxy |
//!   null`; without it `open` does nothing and returns `null`, as a browser
//!   that blocked the popup does.
//! - `close()` is a no-op: script-opened windows do not exist, and the HTML
//!   Standard forbids scripts from closing a window they did not open.
//!   `closed` stays `false` and `opener` stays `null`.
//! - Fonts are not loaded through `FontFace`: `load()` resolves immediately,
//!   `check()` always reports `true`, and the set's `status` is always
//!   `"loaded"`. The set stores added faces so `size`, `has`, `delete`,
//!   `clear` and `forEach` behave as an insertion-ordered set. `FontFaceSet`
//!   events are never fired by the engine, but listeners may be registered.

use js::{JsResult, Realm, Value};

/// Script that builds the members; it evaluates to an object of name/value
/// pairs which [`install`] exposes on `window` and as globals.
const MEMBERS: &str = r#"
(function () {
  function FontFace(family, source, descriptors) {
    var d = descriptors || {};
    this.family = String(family);
    this.source = source;
    this.style = d.style === undefined ? 'normal' : String(d.style);
    this.weight = d.weight === undefined ? 'normal' : String(d.weight);
    this.stretch = d.stretch === undefined ? 'normal' : String(d.stretch);
    this.unicodeRange = d.unicodeRange === undefined ? 'U+0-10FFFF' : String(d.unicodeRange);
    this.display = d.display === undefined ? 'auto' : String(d.display);
    this.status = 'unloaded';
    this.loaded = Promise.resolve(this);
  }
  FontFace.prototype.load = function () {
    this.status = 'loaded';
    return Promise.resolve(this);
  };
  function FontFaceSet() {
    this.__faces = [];
    this.__target = new EventTarget();
    this.status = 'loaded';
    this.ready = Promise.resolve(this);
    this.onloading = null;
    this.onloadingdone = null;
    this.onloadingerror = null;
  }
  FontFaceSet.prototype.add = function (f) {
    if (this.__faces.indexOf(f) < 0) { this.__faces.push(f); }
    return this;
  };
  FontFaceSet.prototype.has = function (f) { return this.__faces.indexOf(f) >= 0; };
  FontFaceSet.prototype['delete'] = function (f) {
    var i = this.__faces.indexOf(f);
    if (i < 0) { return false; }
    this.__faces.splice(i, 1);
    return true;
  };
  FontFaceSet.prototype.clear = function () { this.__faces.length = 0; };
  FontFaceSet.prototype.forEach = function (cb, thisArg) {
    var faces = this.__faces.slice();
    for (var i = 0; i < faces.length; i++) { cb.call(thisArg, faces[i], faces[i], this); }
  };
  FontFaceSet.prototype.check = function () { return true; };
  FontFaceSet.prototype.load = function () { return Promise.resolve([]); };
  FontFaceSet.prototype.addEventListener = function (t, l, o) {
    this.__target.addEventListener(t, l, o);
  };
  FontFaceSet.prototype.removeEventListener = function (t, l, o) {
    this.__target.removeEventListener(t, l, o);
  };
  FontFaceSet.prototype.dispatchEvent = function (e) { return this.__target.dispatchEvent(e); };
  Object.defineProperty(FontFaceSet.prototype, 'size', {
    get: function () { return this.__faces.length; }, configurable: true
  });
  function open(url, target, features) {
    var t = target === undefined ? '_blank' : String(target);
    var u = url === undefined || url === '' ? 'about:blank' : String(url);
    if (t === '_self' || t === '_top' || t === '_parent') {
      if (u !== 'about:blank') { window.location.assign(u); }
      return window;
    }
    var hook = window.__openWindowHook;
    if (typeof hook === 'function') {
      return hook(u, t, features === undefined ? '' : String(features)) || null;
    }
    return null;
  }
  function close() {}
  function reportError(e) {
    var message = (e !== null && typeof e === 'object' && e.message !== undefined)
      ? String(e.message) : String(e);
    var event = new ErrorEvent('error', { message: message, error: e, filename: '',
      lineno: 0, colno: 0, cancelable: true });
    if (window.dispatchEvent(event)) { console.error('Uncaught ' + message); }
  }
  return { FontFace: FontFace, FontFaceSet: FontFaceSet, open: open, close: close,
    reportError: reportError };
})()
"#;

/// Installs `open`, `close`, `reportError`, `FontFace` and `FontFaceSet` on
/// `window` and as globals. Must run after `console`, `EventTarget`,
/// `ErrorEvent` and `window` exist.
pub(crate) fn install(realm: &mut Realm) -> JsResult<()> {
    let Value::Object(members) = realm.evaluate_script(MEMBERS)? else {
        return Ok(());
    };
    for name in ["FontFace", "FontFaceSet", "open", "close", "reportError"] {
        if let Some(value) = members.get(name) {
            crate::interfaces::expose(realm, name, value)?;
        }
    }
    Ok(())
}

/// Builds a fresh `FontFaceSet` for `document.fonts`, or `None` when the
/// interface is not installed in `realm`.
pub(crate) fn new_font_face_set(realm: &Realm) -> Option<Value> {
    realm.evaluate_script("new FontFaceSet()").ok()
}

#[cfg(test)]
mod tests {
    use js::{Realm, Value};

    fn realm() -> Realm {
        let mut realm = Realm::new();
        crate::register_window_with_url(&mut realm, "https://example.test/").unwrap();
        crate::register_document(&mut realm, crate::Document::new()).unwrap();
        realm
    }

    fn eval(realm: &Realm, source: &str) -> Value {
        realm.evaluate_script(source).unwrap()
    }

    #[test]
    fn open_and_close_are_globals_with_documented_behaviour() {
        let realm = realm();
        assert_eq!(
            eval(
                &realm,
                "[typeof open, typeof close, typeof window.open, window.closed, window.opener,\
                 open('https://a.test/', '_blank'), close()].join()"
            ),
            Value::String("function,function,function,false,,,".into())
        );
        assert_eq!(
            eval(
                &realm,
                "window.__openWindowHook = function (u, t) { return { u: u, t: t }; };\
                 var w = open('/x', 'named'); w.u + w.t"
            ),
            Value::String("/xnamed".into())
        );
    }

    #[test]
    fn report_error_dispatches_error_event() {
        let realm = realm();
        assert_eq!(
            eval(
                &realm,
                "var seen = []; window.addEventListener('error', function (e) {\
                   seen.push(e.message + ':' + (e.error === boom)); e.preventDefault(); });\
                 var boom = new Error('bad'); reportError(boom); seen.join()"
            ),
            Value::String("bad:true".into())
        );
    }

    #[test]
    fn font_face_set_behaves_as_loaded_set() {
        let realm = realm();
        assert_eq!(
            eval(
                &realm,
                "var f = new FontFace('Foo', 'url(x.woff2)', { weight: '700' });\
                 var s = document.fonts; s.add(f); s.add(f);\
                 var out = [s.size, s.has(f), s.status, s.check('12px Foo'), f.family, f.weight,\
                            f.status];\
                 s.forEach(function (x) { out.push(x === f); });\
                 out.push(s.delete(f), s.size, typeof s.ready.then, typeof s.load('x').then);\
                 s.addEventListener('loadingdone', function () {});\
                 out.join()"
            ),
            Value::String(
                "1,true,loaded,true,Foo,700,unloaded,true,true,0,function,function".into()
            )
        );
    }

    #[test]
    fn interaction_count_is_zero() {
        assert_eq!(
            eval(&realm(), "performance.interactionCount"),
            Value::Number(0.0)
        );
    }
}
