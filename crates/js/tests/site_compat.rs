//! Language features that real sites' minified scripts depend on.
//!
//! Each case comes from a script on the reCAPTCHA challenge page that
//! linkedin.com serves to unrecognized browsers. Bytecode-only evaluation
//! proves the compiler handles them without the tree-walk fallback.

use js::{ExecutionMode, Realm, Value, eval_with_mode};

fn bytecode(source: &str) -> Value {
    eval_with_mode(source, ExecutionMode::Bytecode)
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn number(source: &str) -> f64 {
    match bytecode(source) {
        Value::Number(value) => value,
        other => panic!("{source}: expected a number, got {other:?}"),
    }
}

#[test]
fn nested_function_declarations_are_hoisted_with_live_captures() {
    // Called before their declarations, mutually recursive, and reading a
    // local assigned after hoisting.
    assert_eq!(
        bytecode(
            "function outer(a) {
                var k = 10;
                var early = later();
                function add(x) { return x + a + k; }
                function even(n) { return n == 0 ? true : odd(n - 1); }
                function odd(n) { return n == 0 ? false : even(n - 1); }
                k = 20;
                return early + ':' + add(1) + ':' + even(10);
                function later() { return 'h'; }
            }
            outer(5)"
        ),
        Value::String("h:26:true".into())
    );
}

#[test]
fn block_function_declarations_are_scoped_to_their_block() {
    assert_eq!(
        number(
            "(function () {
                var total = 0;
                { function b() { return 7; } total += b(); }
                if (true) { function c() { return 8; } total += c(); }
                return total;
            })()"
        ),
        15.0
    );
}

#[test]
fn for_in_and_for_of_assign_to_existing_targets() {
    assert_eq!(
        number("var o = { a: 1, b: 2 }, k, n = 0; for (k in o) n += o[k]; n"),
        3.0
    );
    assert_eq!(number("var t = {}; for (t.v of [1, 2, 3]); t.v"), 3.0);
    // The last key stays visible after the loop, as with a plain assignment.
    assert_eq!(
        bytecode("var last; for (last in { x: 1, y: 2 }); last"),
        Value::String("y".into())
    );
}

#[test]
fn for_initializer_allows_parenthesized_in() {
    assert_eq!(
        number(
            "var o = { a: 1 }, s = 0; for (var i = 0, n = ('a' in o) ? 3 : 0; i < n; i++) s += i; s"
        ),
        3.0
    );
}

#[test]
fn of_is_a_contextual_keyword() {
    assert_eq!(number("var of = 3; of + 1"), 4.0);
    assert_eq!(number("var o = { of: 2 }; o.of"), 2.0);
    assert_eq!(
        number("var t = 0, list = [4, 5]; for (let of of list) t += of; t"),
        9.0
    );
}

#[test]
fn function_call_and_apply_set_the_receiver() {
    assert_eq!(
        number("(function (a, b) { return this.x + a + b; }).call({ x: 1 }, 2, 3)"),
        6.0
    );
    assert_eq!(
        number("(function (a, b) { return this.x + a + b; }).apply({ x: 10 }, [20, 30])"),
        60.0
    );
    assert_eq!(number("(function () { return 4; }).apply(null)"), 4.0);
    // An own property shadows the inherited method.
    assert_eq!(number("function g() {} g.call = 7; g.call"), 7.0);
    assert!(
        eval_with_mode(
            "var o = { call: (function(){}).call }; o.call()",
            ExecutionMode::Bytecode
        )
        .is_err()
    );
}

#[test]
fn top_level_this_is_the_global_object() {
    let realm = Realm::new();
    assert_eq!(
        realm.evaluate_script("this === globalThis").unwrap(),
        Value::Boolean(true)
    );
    assert_eq!(
        realm
            .evaluate_script("(function () { return this === globalThis; }).call(this)")
            .unwrap(),
        Value::Boolean(true)
    );
}
