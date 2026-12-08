//! Function declarations in blocks: block scoping plus the sloppy-mode
//! (Annex B) `var` copy that legacy scripts rely on.

use js::{ExecutionMode, Value, eval_with_mode};

fn bytecode(source: &str) -> Value {
    eval_with_mode(source, ExecutionMode::Bytecode)
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn sloppy_block_functions_are_visible_after_their_block_runs() {
    assert_eq!(
        bytecode("(function () { if (true) { function g() { return 4; } } return g(); })()"),
        Value::Number(4.0)
    );
    assert_eq!(
        bytecode("if (true) { function h() { return 5; } } h()"),
        Value::Number(5.0)
    );
    // The outer binding exists from the start but is only assigned when the
    // declaration is reached.
    assert_eq!(
        bytecode(
            "(function () { var before = typeof g; { function g() {} } return before + typeof g; })()"
        ),
        Value::String("undefinedfunction".into())
    );
}

#[test]
fn strict_code_and_lexical_conflicts_keep_block_functions_in_their_block() {
    assert_eq!(
        bytecode("(function () { 'use strict'; { function g() {} } return typeof g; })()"),
        Value::String("undefined".into())
    );
    assert_eq!(
        bytecode("(function () { let g = 1; { function g() {} } return g; })()"),
        Value::Number(1.0)
    );
}
