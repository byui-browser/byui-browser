//! Regression tests for the prototype-based built-in library: `Array`,
//! `Function`, `Object`, `String`, `Number`, `Symbol`, `Date`, `Promise`,
//! the collections, `Proxy`, `BigInt`, and `TextDecoder`.
//!
//! The checks live in `tests/builtins/*.js`; each line calls
//! `t(name, thunk, expected)`. Every check runs on the bytecode VM (through
//! a realm) and on the tree-walk interpreter, which share the library.

use js::{ExecutionMode, Realm, Value, eval_with_mode};

const HARNESS: &str = "var fails = [];
function t(name, f, expected) {
  try {
    var actual = f();
    if (actual !== expected) { fails.push(name + ': got ' + actual + ', expected ' + expected); }
  } catch (e) { fails.push(name + ' threw ' + e); }
}
";

fn run_checks(checks: &str) {
    let source = format!("{HARNESS}{checks}\nfails.join('\\n')");
    let realm = Realm::new();
    let vm = realm.evaluate_script(&source).expect("realm run");
    assert_eq!(vm, Value::String(String::new()), "bytecode failures");
    // The tree-walk interpreter does not run `for-of` or classes; checks
    // using them are skipped there.
    let tree = eval_with_mode(&source, ExecutionMode::Interpreter).expect("interpreter run");
    let tree_failures: Vec<&str> = match &tree {
        Value::String(text) => text
            .lines()
            .filter(|line| !line.contains("only supported by the bytecode compiler"))
            .collect(),
        other => panic!("unexpected interpreter result {other:?}"),
    };
    assert!(
        tree_failures.is_empty(),
        "interpreter failures: {tree_failures:?}"
    );
}

#[test]
fn array_function_object_string_and_number_prototypes() {
    run_checks(include_str!("builtins/core.js"));
}

#[test]
fn date_proxy_bigint_collections_and_text_decoding() {
    run_checks(include_str!("builtins/library.js"));
}

#[test]
fn prototypes_are_shared_patchable_objects() {
    let realm = Realm::new();
    let result = realm
        .evaluate_script(
            "Array.prototype.lastItem = function () { return this[this.length - 1]; };
             var a = [1, 2, 3].lastItem();
             var b = Object.getPrototypeOf([]) === Array.prototype;
             var c = [].push === Array.prototype.push;
             var d = Array.prototype.slice.call({ length: 2, 0: 'x', 1: 'y' }).join('');
             delete Array.prototype.lastItem;
             a + ',' + b + ',' + c + ',' + d + ',' + typeof [].lastItem",
        )
        .unwrap();
    assert_eq!(result.to_string(), "3,true,true,xy,undefined");
}

#[test]
fn promise_reactions_run_as_microtasks_after_the_script() {
    let realm = Realm::new();
    realm
        .evaluate_script(
            "var order = [];
             Promise.resolve(1).then(function (v) { order.push('a' + v); return Promise.resolve(2); })
               .then(function (v) { order.push('b' + v); });
             Promise.reject(new Error('x')).catch(function (e) { order.push('c' + e.message); })
               .finally(function () { order.push('f'); });
             Promise.all([1, Promise.resolve(2)]).then(function (v) { order.push('all' + v.join('')); });
             Promise.allSettled([Promise.reject(1), 2]).then(function (r) {
               order.push(r[0].status + r[1].value);
             });
             Promise.race([new Promise(function () {}), Promise.resolve('r')])
               .then(function (v) { order.push('race' + v); });
             new Promise(function () { throw new TypeError('boom'); })
               .then(null, function (e) { order.push(e.name); });
             order.push('sync');",
        )
        .unwrap();
    let order = realm.evaluate_script("order.join(' ')").unwrap();
    assert_eq!(
        order.to_string(),
        "sync a1 cx TypeError f all12 rejected2 racer b2"
    );
}

#[test]
fn callbacks_from_native_methods_see_realm_globals() {
    let realm = Realm::new();
    realm.evaluate_script("var offset = 10;").unwrap();
    let result = realm
        .evaluate_script("[1, 2].map(function (x) { return x + offset; }).join()")
        .unwrap();
    assert_eq!(result.to_string(), "11,12");
}

#[test]
fn bound_and_indirect_calls_run_in_the_calling_vm() {
    let realm = Realm::new();
    let result = realm
        .evaluate_script(
            "var f = function f(a, b) { return this.base + a + b; };
             var g = f.bind({ base: 100 }, 1);
             var call = f.call;
             [g(2), f.call({ base: 1 }, 2, 3), f.apply({ base: 2 }, [3, 4]),
              call.call(f, { base: 3 }, 0, 0), g.length, g.name].join()",
        )
        .unwrap();
    assert_eq!(result.to_string(), "103,6,9,3,1,bound f");
}
