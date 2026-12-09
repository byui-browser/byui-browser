//! Sprint 6 JIT correctness gate.
//!
//! The cases in this file are deliberately small and deterministic.  The
//! interpreter and bytecode VM are the independent baselines; the JIT run uses
//! the portable backend and therefore also verifies the required VM fallback
//! for code the backend does not yet execute.

use js::bytecode::compile;
use js::jit::{JitEngine, NativeBackend, TargetArch, TierPolicy};
use js::runtime::ExecutionLimits;
use js::{
    ExecutionMode, JsError, JsErrorCategory, Object, Realm, Value, Vm, eval_with_mode_and_limits,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    value: Option<String>,
    category: Option<JsErrorCategory>,
    message: Option<String>,
    thrown: Option<String>,
}

fn outcome(result: Result<Value, JsError>) -> Outcome {
    match result {
        Ok(value) => Outcome {
            value: Some(value.to_string()),
            category: None,
            message: None,
            thrown: None,
        },
        Err(error) => Outcome {
            value: None,
            category: Some(error.category),
            message: Some(error.message),
            thrown: error.thrown.map(|value| value.to_string()),
        },
    }
}

fn interpreter(source: &str, limits: ExecutionLimits) -> Outcome {
    outcome(eval_with_mode_and_limits(
        source,
        ExecutionMode::Interpreter,
        limits,
    ))
}

fn vm(source: &str, limits: ExecutionLimits) -> Outcome {
    let result =
        parse_and_compile(source).and_then(|chunk| Vm::new().execute_with_limits(&chunk, limits));
    outcome(result)
}

fn jit(source: &str, limits: ExecutionLimits) -> Outcome {
    let mut vm = Vm::new();
    let backend = NativeBackend::new(TargetArch::Portable).expect("portable backend");
    vm.set_jit_engine(Some(JitEngine::with_backend(
        TierPolicy {
            promote_after_calls: 1,
            promote_after_loop_iterations: 1,
            ..TierPolicy::default()
        },
        Arc::new(backend),
    )));
    let result = parse_and_compile(source).and_then(|chunk| vm.execute_with_limits(&chunk, limits));
    outcome(result)
}

fn parse_and_compile(source: &str) -> Result<js::bytecode::Chunk, JsError> {
    let program = js::parse(source).map_err(|error| JsError::new(error.to_string()))?;
    compile(&program).map_err(|error| JsError::new(error.to_string()))
}

fn assert_all_tiers(source: &str) {
    let limits = ExecutionLimits::default();
    let expected = interpreter(source, limits);
    assert_eq!(vm(source, limits), expected, "VM mismatch for {source}");
    assert_eq!(jit(source, limits), expected, "JIT mismatch for {source}");
}

#[test]
fn values_errors_and_effects_match_across_tiers() {
    for source in [
        "1 + 2 * 3",
        "let s = 0; for (let i = 0; i < 8; i = i + 1) { s = s + i; } s",
        "let object = {}; object.count = 1; object.count = object.count + 2; object.count",
        "try { throw 'sentinel'; } catch (error) { error + '!'; }",
        "function add(a, b) { return a + b; } add(2, 5)",
        "function make() { let n = 3; return function (x) { return x + n; }; } make()(4)",
        "throw 17",
    ] {
        assert_all_tiers(source);
    }
}

#[test]
fn unsupported_closures_and_properties_are_explicitly_correct_fallbacks() {
    for source in [
        "function make() { let n = 1; return () => n; } make()()",
        "function read(object) { return object.value; } read({ value: 9 })",
    ] {
        assert_all_tiers(source);
    }
}

#[test]
fn limits_match_between_vm_and_jit() {
    let limits = ExecutionLimits {
        step_limit: 12,
        loop_iteration_limit: 3,
        ..ExecutionLimits::default()
    };
    let source = "let i = 0; while (true) { i = i + 1; }";
    let expected = interpreter(source, limits);
    assert_eq!(vm(source, limits), expected);
    assert_eq!(jit(source, limits), expected);
}

#[test]
fn script_mutations_match_across_the_baseline_and_jit_realms() {
    fn run(jit: bool) -> (Outcome, Object) {
        let object = Object::new();
        object.set("count", Value::Number(0.0));
        let mut realm = Realm::new();
        realm
            .register_global_value("state", Value::Object(object.clone()))
            .unwrap();
        if jit {
            realm.set_jit_engine(Some(JitEngine::with_backend(
                TierPolicy {
                    promote_after_calls: 1,
                    promote_after_loop_iterations: 1,
                    ..TierPolicy::default()
                },
                Arc::new(NativeBackend::new(TargetArch::Portable).unwrap()),
            )));
        }
        let source = "function increment() { state.count = state.count + 1; } increment(); increment(); state.count";
        (outcome(realm.evaluate_script(source)), object)
    }

    let (baseline, baseline_object) = run(false);
    let (optimized, optimized_object) = run(true);
    assert_eq!(optimized, baseline);
    assert_eq!(baseline_object.get("count"), Some(Value::Number(2.0)));
    assert_eq!(optimized_object.get("count"), Some(Value::Number(2.0)));
}

#[test]
fn host_calls_have_the_same_result_and_effect_count() {
    fn realm_with_counter(counter: &Arc<AtomicUsize>, jit: bool) -> Realm {
        let seen = Arc::clone(counter);
        let mut realm = Realm::new();
        realm
            .register_global_function(
                "record",
                Arc::new(move |args| {
                    seen.fetch_add(1, Ordering::SeqCst);
                    Ok(args.first().cloned().unwrap_or(Value::Undefined))
                }),
            )
            .unwrap();
        if jit {
            realm.set_jit_engine(Some(JitEngine::with_backend(
                TierPolicy {
                    promote_after_calls: 1,
                    ..TierPolicy::default()
                },
                Arc::new(NativeBackend::new(TargetArch::Portable).unwrap()),
            )));
        }
        realm
    }

    let baseline_calls = Arc::new(AtomicUsize::new(0));
    let jit_calls = Arc::new(AtomicUsize::new(0));
    let source = "function f(x) { return record(x); } f(4)";
    let baseline = outcome(realm_with_counter(&baseline_calls, false).evaluate_script(source));
    let optimized = outcome(realm_with_counter(&jit_calls, true).evaluate_script(source));
    assert_eq!(optimized, baseline);
    assert_eq!(baseline_calls.load(Ordering::SeqCst), 1);
    assert_eq!(jit_calls.load(Ordering::SeqCst), 1);
}
