//! Object literal methods and `get`/`set` accessors, compiled to bytecode.

use js::{ExecutionMode, Value, eval_with_mode};

fn bytecode(source: &str) -> Value {
    eval_with_mode(source, ExecutionMode::Bytecode)
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn shorthand_methods_receive_the_object_and_capture_locals() {
    assert_eq!(
        bytecode(
            "(function () {
                var base = 40;
                var o = { n: 2, total() { return base + this.n; }, 'quoted'(a) { return a; } };
                return o.total() + o.quoted(0);
            })()"
        ),
        Value::Number(42.0)
    );
}

#[test]
fn getters_and_setters_run_with_the_object_as_this() {
    assert_eq!(
        bytecode(
            "var o = {
                stored: 1,
                get double() { return this.stored * 2; },
                set double(v) { this.stored = v / 2; }
            };
            o.double = 10;
            o.double + o['double']"
        ),
        Value::Number(20.0)
    );
    assert_eq!(
        bytecode("var k = 'dyn'; var o = { get [k]() { return 7; } }; o.dyn"),
        Value::Number(7.0)
    );
}

#[test]
fn get_and_set_remain_ordinary_keys() {
    assert_eq!(
        bytecode("var get = 1; var o = { get: 2, set(v) { return v; }, get }; o.get + o.set(3)"),
        // The later shorthand `get` replaces `get: 2`.
        Value::Number(4.0)
    );
    assert_eq!(
        bytecode("var o = { get get() { return 4; } }; o.get"),
        Value::Number(4.0)
    );
}
