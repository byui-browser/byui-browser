use js::{Realm, Value};
use webapis::register_window_with_url;

fn evaluate(realm: &mut Realm, script: &str) -> bool {
    let result = realm.evaluate_script(script);
    matches!(result, Ok(Value::Boolean(true)))
}

fn realm() -> Realm {
    let mut realm = Realm::new();
    register_window_with_url(&mut realm, "https://example.test/").unwrap();
    realm
}

#[test]
fn headers_mutate_and_normalize_values() {
    let mut realm = realm();

    assert!(evaluate(
        &mut realm,
        "var h = new Headers([['X-Test', ' one '], ['x-test', 'two']]);\
         h.get('X-TEST') === 'one, two' && h.has('x-test') &&\
         h.set('X-Test', 'three') === undefined && h.get('x-test') === 'three' &&\
         h.append('X-Test', 'four') === undefined && h.get('x-test') === 'three, four' &&\
         h.delete('X-Test') === undefined && !h.has('x-test')"
    ));
}

#[test]
fn headers_iterate_and_support_for_each_this_arg() {
    let mut realm = realm();

    assert!(evaluate(
        &mut realm,
        "var h = new Headers({Zeta: 'z', Alpha: 'a'});\
         var pairs = []; var receiver = {count: 0};\
         h.forEach(function (value, name, collection) {\
           this.count++; pairs.push(name + '=' + value + ':' + (collection === h));\
         }, receiver);\
         var entries = h.entries(); var first = entries.next();\
         var keys = []; for (var key of h.keys()) keys.push(key);\
         receiver.count === 2 && pairs.join('|') === 'alpha=a:true|zeta=z:true' &&\
         first.value[0] === 'alpha' && first.value[1] === 'a' &&\
         keys.join(',') === 'alpha,zeta' && h[Symbol.iterator]().next().value[0] === 'alpha'"
    ));
}

#[test]
fn headers_can_be_cloned_from_another_headers_object() {
    let mut realm = realm();

    assert!(evaluate(
        &mut realm,
        "var original = new Headers({'X-Test': 'one'});\
         var copy = new Headers(original); copy.append('x-test', 'two');\
         original.get('x-test') === 'one' && copy.get('x-test') === 'one, two'"
    ));
}
