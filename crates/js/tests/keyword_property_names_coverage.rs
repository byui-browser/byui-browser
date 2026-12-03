//! Every statement keyword is a valid property name (ECMAScript
//! `IdentifierName`) in member access, optional chains, object literal keys,
//! methods, and class bodies, and still works as a keyword elsewhere.

use js::bytecode::compile;
use js::runtime::evaluate_program;
use js::{JsError, Value, Vm, parse};

fn run_tree(source: &str) -> Result<Value, JsError> {
    evaluate_program(&parse(source).expect("source should parse"))
}

fn run_vm(source: &str) -> Result<Value, JsError> {
    let program = parse(source).expect("source should parse");
    Vm::new().execute(&compile(&program).expect("source should compile"))
}

/// Runs `source` on both engines and requires the same successful result.
fn show(source: &str) -> Value {
    let tree = run_tree(source).unwrap_or_else(|error| panic!("tree `{source}`: {error:?}"));
    let vm = run_vm(source).unwrap_or_else(|error| panic!("vm `{source}`: {error:?}"));
    assert_eq!(format!("{tree:?}"), format!("{vm:?}"), "{source}");
    vm
}

/// Runs `source` on the bytecode VM only, for features the tree-walk
/// evaluator does not implement (classes, `for...of`).
fn show_vm(source: &str) -> Value {
    run_vm(source).unwrap_or_else(|error| panic!("vm `{source}`: {error:?}"))
}

fn number(value: f64) -> Value {
    Value::Number(value)
}

/// The keywords this change added to the accepted property names, plus the
/// pre-existing ones as a regression guard.
const NEW_KEYWORDS: [&str; 12] = [
    "do", "for", "throw", "try", "catch", "finally", "break", "continue", "switch", "case",
    "default", "of",
];

const OLD_KEYWORDS: [&str; 24] = [
    "let",
    "var",
    "const",
    "if",
    "else",
    "while",
    "function",
    "return",
    "class",
    "extends",
    "new",
    "this",
    "super",
    "true",
    "false",
    "null",
    "undefined",
    "typeof",
    "void",
    "delete",
    "in",
    "instanceof",
    "static",
    "get",
];

#[test]
fn member_access_with_each_new_keyword() {
    for keyword in NEW_KEYWORDS {
        let source = format!("let o = {{ {keyword}: 7 }}; o.{keyword}");
        assert_eq!(show(&source), number(7.0), "{keyword}");
    }
}

#[test]
fn assignment_to_keyword_members() {
    for keyword in NEW_KEYWORDS {
        let source = format!("let o = {{}}; o.{keyword} = 3; o.{keyword} += 4; o.{keyword}");
        assert_eq!(show(&source), number(7.0), "{keyword}");
    }
}

#[test]
fn optional_chaining_with_each_new_keyword() {
    for keyword in NEW_KEYWORDS {
        let source = format!("let o = {{ {keyword}: 5 }}; o?.{keyword}");
        assert_eq!(show(&source), number(5.0), "{keyword}");
        let missing = format!("let o = null; o?.{keyword} === undefined");
        assert_eq!(show(&missing), Value::Boolean(true), "{keyword}");
    }
}

#[test]
fn method_calls_named_after_keywords() {
    for keyword in NEW_KEYWORDS {
        let source =
            format!("let o = {{ {keyword}: function (x) {{ return x + 1; }} }}; o.{keyword}(41)");
        assert_eq!(show(&source), number(42.0), "{keyword}");
    }
}

#[test]
fn class_methods_named_after_keywords() {
    for keyword in NEW_KEYWORDS {
        let source = format!("class C {{ {keyword}() {{ return 9; }} }}; new C().{keyword}()");
        assert_eq!(show_vm(&source), number(9.0), "{keyword}");
    }
}

#[test]
fn promise_style_chains_parse() {
    let source = "let p = { then: function (f) { return this; }, \
                  catch: function (f) { return this; }, \
                  finally: function (f) { return 11; } }; p.then(1).catch(2).finally(3)";
    assert_eq!(show(source), number(11.0));
}

#[test]
fn array_of_style_static_call() {
    let source = "class A { static of(a, b) { return a * b; } }; A.of(6, 7)";
    assert_eq!(show_vm(source), number(42.0));
}

#[test]
fn existing_keyword_names_still_work() {
    for keyword in OLD_KEYWORDS {
        // `static` and `get` are contextual, the rest are reserved words.
        let source = format!("let o = {{ {keyword}: 2 }}; o.{keyword}");
        assert_eq!(show(&source), number(2.0), "{keyword}");
    }
}

#[test]
fn all_keyword_properties_sum_together() {
    let source = "let o = { do: 1, for: 2, throw: 3, try: 4, catch: 5, finally: 6, \
                  break: 7, continue: 8, switch: 9, case: 10, default: 11, of: 12 }; \
                  o.do + o.for + o.throw + o.try + o.catch + o.finally + o.break + \
                  o.continue + o.switch + o.case + o.default + o.of";
    assert_eq!(show(source), number(78.0));
}

#[test]
fn escaped_keywords_are_valid_names_too() {
    assert_eq!(show("let o = { for: 4 }; o.\\u0066or"), number(4.0));
}

#[test]
fn keywords_keep_their_statement_meaning() {
    assert_eq!(
        show_vm("let s = 0; for (let i = 0; i < 4; i++) { s += i; } s"),
        number(6.0)
    );
    assert_eq!(
        show_vm("let s = 0; for (const x of [1, 2, 3]) { s += x; } s"),
        number(6.0)
    );
    assert_eq!(
        show_vm("let i = 0; do { i++; } while (i < 3); i"),
        number(3.0)
    );
    assert_eq!(
        show_vm("let r = 0; try { throw 1; } catch (e) { r = e + 1; } finally { r += 10; } r"),
        number(12.0)
    );
    assert_eq!(
        show_vm(
            "let r = 0; switch (2) { case 1: r = 1; break; case 2: r = 2; break; default: r += 5; } r"
        ),
        number(2.0)
    );
    assert_eq!(
        show_vm(
            "let s = 0; for (let i = 0; i < 9; i++) { if (i == 2) continue; if (i == 5) break; s += i; } s"
        ),
        number(8.0)
    );
}

#[test]
fn a_keyword_property_next_to_a_keyword_statement_in_one_program() {
    let source = "let o = { for: 1, do: 2 }; let t = 0; \
                  for (let i = 0; i < 3; i++) { t += o.for + o.do; } t";
    assert_eq!(show(source), number(9.0));
}

#[test]
fn missing_property_names_are_still_syntax_errors() {
    for source in [
        "let o = {}; o.",
        "let o = {}; o.(",
        "let o = {}; o.1",
        "let o = {}; o.+",
    ] {
        assert!(parse(source).is_err(), "{source}");
    }
}

#[test]
#[ignore = "bug: a matched `case` that falls through into `default:` fails with \"bytecode operand stack underflow\" (pre-existing, found while testing keyword handling)"]
fn switch_case_falls_through_into_default() {
    assert_eq!(
        show_vm("let r = 0; switch (2) { case 2: r = 2; default: r += 5; } r"),
        number(7.0)
    );
}
