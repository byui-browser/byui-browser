//! Callbacks the host invokes outside a script evaluation still see the
//! realm's globals, including bound functions and `Reflect.apply`.

use js::{Realm, Value};

#[test]
fn bound_callbacks_called_by_the_host_see_realm_globals() {
    let mut realm = Realm::new();
    realm
        .register_global_value("hostValue", Value::Number(7.0))
        .unwrap();
    let Ok(Value::Function(bound)) = realm.evaluate_script(
        "var seen = 0; (function (n) { seen = hostValue + n + this.k; }).bind({k: 1}, 2)",
    ) else {
        panic!("bound function");
    };
    realm
        .script_evaluator()
        .call_with_this_reentrant(&bound, Value::Undefined, &[])
        .unwrap();
    assert_eq!(realm.evaluate_script("seen"), Ok(Value::Number(10.0)));
}

#[test]
fn reflect_apply_calls_with_receiver_and_arguments() {
    assert_eq!(
        js::eval("Reflect.apply(function (a, b) { return this.x + a + b; }, {x: 1}, [2, 3])"),
        Ok(Value::Number(6.0))
    );
}
