//! `for await (... of ...)` over async and sync iterables.

use js::{Realm, Value};

#[test]
fn for_await_iterates_async_and_sync_iterables() {
    let realm = Realm::new();
    realm
        .evaluate_script(
            "var out = [];\
             var source = {}; source[Symbol.asyncIterator] = function () {\
               var i = 0;\
               return { next: function () { return Promise.resolve({ done: i >= 2, value: i++ }); } };\
             };\
             (async function () {\
               for await (const x of [1, Promise.resolve(2)]) out.push(x);\
               for await (let y of source) { if (y === 5) continue; out.push('a' + y); }\
               for await (var z of ['q']) { out.push(z); break; }\
             })();",
        )
        .unwrap();
    assert_eq!(
        realm.evaluate_script("out.join()"),
        Ok(Value::String("1,2,a0,a1,q".into()))
    );
}

#[test]
fn for_await_outside_async_functions_is_rejected() {
    assert!(js::parse("function f() { for await (const x of y) {} }").is_err());
}
