//! The global object as `this`, as the fallback for global names, and as the
//! mirror of top-level `var` and function bindings, plus the `this` value of
//! sloppy, strict, and method calls.

use js::{Object, Realm, Value};

fn eval(realm: &Realm, source: &str) -> Value {
    realm
        .evaluate_script(source)
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn top_level_this_supports_minified_global_idioms() {
    let realm = Realm::new();
    eval(&realm, "this.gbar_ = this.gbar_ || {}; this.gbar_.n = 1;");
    assert_eq!(
        eval(&realm, "var h = this || self; h.gbar_.n + gbar_.n"),
        Value::Number(2.0)
    );
    assert_eq!(
        eval(
            &realm,
            "(function () { return this === globalThis; }).call(this)"
        ),
        Value::Boolean(true)
    );
}

#[test]
fn sloppy_functions_without_a_receiver_see_the_global_object() {
    let realm = Realm::new();
    assert_eq!(
        eval(
            &realm,
            "(function (_) { var window = this; return window === globalThis; })({})"
        ),
        Value::Boolean(true)
    );
    assert_eq!(
        eval(
            &realm,
            "function f() { return this; } f.call(null) === globalThis"
        ),
        Value::Boolean(true)
    );
    assert_eq!(
        eval(&realm, "(function () { 'use strict'; return this; })()"),
        Value::Undefined
    );
    // Functions nested in strict code are strict too.
    assert_eq!(
        eval(
            &realm,
            "(function () { 'use strict'; return function () { return this; }; })()()"
        ),
        Value::Undefined
    );
    assert_eq!(
        eval(
            &realm,
            "var o = { m: function () { return this; } }; o.m() === o"
        ),
        Value::Boolean(true)
    );
}

#[test]
fn global_object_properties_resolve_as_global_names() {
    let realm = Realm::new();
    eval(&realm, "globalThis.google = { kEI: 'x' };");
    assert_eq!(eval(&realm, "google.kEI"), Value::String("x".into()));
    assert_eq!(
        eval(&realm, "typeof google"),
        Value::String("object".into())
    );
    eval(&realm, "google = 5;");
    assert_eq!(eval(&realm, "globalThis.google"), Value::Number(5.0));
    assert_eq!(
        realm.evaluate_script("ghost = 1").unwrap_err().message,
        "`ghost` is not defined"
    );
}

#[test]
fn top_level_var_and_function_bindings_appear_on_the_global_object() {
    let realm = Realm::new();
    eval(&realm, "var counter = 1; function helper() { return 2; }");
    assert_eq!(
        eval(&realm, "globalThis.counter + globalThis.helper()"),
        Value::Number(3.0)
    );
    eval(&realm, "counter = 10;");
    assert_eq!(eval(&realm, "this.counter"), Value::Number(10.0));
}

#[test]
fn a_host_object_registered_as_global_this_becomes_the_global_object() {
    let mut realm = Realm::new();
    let window = Object::new();
    realm
        .register_global_value("window", Value::Object(window.clone()))
        .unwrap();
    realm
        .register_global_value("globalThis", Value::Object(window.clone()))
        .unwrap();
    realm
        .register_global_value("later", Value::Number(4.0))
        .unwrap();
    assert_eq!(
        eval(&realm, "this === window && globalThis === window"),
        Value::Boolean(true)
    );
    // Globals registered before and after are properties of the window.
    assert_eq!(
        eval(&realm, "window.window === window && window.later"),
        Value::Number(4.0)
    );
    eval(&realm, "window.flag = 7; var mirrored = 8;");
    assert_eq!(eval(&realm, "flag"), Value::Number(7.0));
    assert_eq!(window.get("mirrored"), Some(Value::Number(8.0)));
}

#[test]
fn call_and_apply_spread_array_likes_and_keep_receivers() {
    let realm = Realm::new();
    assert_eq!(
        eval(
            &realm,
            "function sum(a, b, c) { return this.base + a + b + c; }
             function forward() { return sum.apply({ base: 100 }, arguments); }
             forward(1, 2, 3)"
        ),
        Value::Number(106.0)
    );
    assert_eq!(
        eval(
            &realm,
            "var o = { n: 3, m: function (k) { return this.n * k; } };
             o.m.call({ n: 5 }, 2) + o.m.apply(o, { length: 1, 0: 4 })"
        ),
        Value::Number(22.0)
    );
}
