//! Runtime errors from bytecode carry the script name, line, and column of
//! the failing call, `new`, or property read.

use js::{Realm, Value};

#[test]
fn property_read_errors_report_line_and_column() {
    let realm = Realm::new();
    let error = realm
        .evaluate_named_script(
            "var a = 1;\nvar b = undefined;\n  var c = b.open;",
            Some("https://example.test/app.js"),
        )
        .unwrap_err();
    assert_eq!(error.message, "Cannot read property `open` of undefined");
    let location = error.location.expect("location");
    assert_eq!((location.line, location.column), (3, 12));
    assert_eq!(error.script.as_deref(), Some("https://example.test/app.js"));
    assert_eq!(
        error.describe(),
        "Cannot read property `open` of undefined (at https://example.test/app.js:3:12)"
    );
}

#[test]
fn errors_inside_functions_report_the_innermost_position() {
    let realm = Realm::new();
    let error = realm
        .evaluate_named_script(
            "function outer() { return inner(); }\nfunction inner() { return missing(); }\nouter();",
            Some("lib.js"),
        )
        .unwrap_err();
    let location = error.location.expect("location");
    assert_eq!(location.line, 2);
    assert_eq!(error.script.as_deref(), Some("lib.js"));
}

#[test]
fn uncaught_throws_and_minified_columns_are_located() {
    let realm = Realm::new();
    let error = realm
        .evaluate_script("var x=1;var y=2;throw new Error('boom')")
        .unwrap_err();
    let location = error.location.expect("location");
    assert_eq!((location.line, location.column), (1, 23));
    assert_eq!(error.script, None);
    assert_eq!(error.source_position().as_deref(), Some("1:23"));
}

#[test]
fn caught_errors_keep_working_and_plain_eval_has_locations() {
    let realm = Realm::new();
    assert_eq!(
        realm.evaluate_script("try { null.x } catch (e) { e instanceof Error }"),
        Ok(Value::Boolean(true))
    );
    let error = js::eval("\n\nnull.foo").unwrap_err();
    assert_eq!(error.location.map(|location| location.line), Some(3));
}

#[test]
fn chunks_store_a_sparse_position_table() {
    let source = "a.b; c(); d.e.f; 1 + 2;";
    let program = js::parse(source).unwrap();
    let chunk = js::bytecode::compile_script(
        &program,
        std::sync::Arc::new(js::bytecode::ScriptSource::new(None, source)),
    )
    .unwrap();
    assert!(!chunk.locations.is_empty());
    assert!(chunk.locations.len() < chunk.code.len());
    let offsets: Vec<u32> = chunk.locations.iter().map(|(_, l)| l.offset).collect();
    assert!(offsets.contains(&1), "{offsets:?}");
}
