//! Tests for deterministic profiling and tier-up thresholds (issue #495).
//!
//! Nothing here reads a clock: counters count calls and backward jumps, so
//! every expectation is exact.

use js::bytecode::{Chunk, compile};
use js::jit::{JitEngine, ProfileSnapshot, TierPolicy, TierUpReason, TierUpRequest};
use js::runtime::ExecutionLimits;
use js::{JsErrorCategory, Realm, Value, Vm, parse};

fn compiled(source: &str) -> Chunk {
    compile(&parse(source).unwrap()).unwrap()
}

fn engine(policy: TierPolicy) -> JitEngine {
    JitEngine::new(policy)
}

fn run_with(
    chunk: &Chunk,
    engine: Option<&JitEngine>,
    limits: ExecutionLimits,
) -> Result<Value, js::JsError> {
    let mut vm = Vm::new();
    vm.set_jit_engine(engine.cloned());
    vm.execute_with_limits(chunk, limits)
}

/// Thresholds so high that nothing is ever requested.
fn quiet() -> TierPolicy {
    TierPolicy {
        promote_after_calls: u64::MAX,
        promote_after_loop_iterations: u64::MAX,
        ..TierPolicy::default()
    }
}

const TWO_FUNCTIONS: &str = "function f(a) { return a + 1; } \
    function g(a) { return a * 2; } \
    f(1) + f(2) + f(3) + g(1)";

const LOOPER: &str = "function f(n) { var i = 0; while (i < n) { i = i + 1; } return i; } \
    f(10) + f(5)";

// --------------------------------------------------------------- defaults

#[test]
fn documented_defaults() {
    let policy = TierPolicy::default();
    assert!(policy.profiling);
    assert_eq!(policy.promote_after_calls, 50);
    assert_eq!(policy.promote_after_loop_iterations, 1000);
    assert_eq!(policy.max_tracked_functions, 4096);
    assert_eq!(policy.max_pending_requests, 64);
    assert_eq!(policy.promote_after_toplevel_loop_iterations, 1000);
    assert_eq!(policy.max_tracked_loops, 256);
    assert!(!TierPolicy::disabled().profiling);
}

#[test]
fn is_hot_follows_either_trigger_and_zero_disables_one() {
    let policy = TierPolicy {
        promote_after_calls: 3,
        promote_after_loop_iterations: 10,
        ..TierPolicy::default()
    };
    assert!(!policy.is_hot(2, 9));
    assert!(policy.is_hot(3, 0));
    assert!(policy.is_hot(0, 10));
    let calls_off = TierPolicy {
        promote_after_calls: 0,
        ..policy
    };
    assert!(!calls_off.is_hot(1_000_000, 9));
    assert!(calls_off.is_hot(0, 10));
}

// ----------------------------------------------------- identity and counts

#[test]
fn counters_belong_to_the_right_function_identity() {
    let chunk = compiled(TWO_FUNCTIONS);
    let engine = engine(quiet());
    run_with(&chunk, Some(&engine), ExecutionLimits::default()).unwrap();
    let f = engine.profile(&chunk.functions[0].chunk).unwrap();
    let g = engine.profile(&chunk.functions[1].chunk).unwrap();
    assert_eq!(f.calls, 3, "f was called three times");
    assert_eq!(g.calls, 1, "g was called once");
    assert_eq!(f.loop_iterations + g.loop_iterations, 0);
    // The top-level program is not a function body and is not tracked.
    assert_eq!(engine.tracked_functions(), 2);
}

#[test]
fn counts_accumulate_across_executions_of_the_same_chunk() {
    let chunk = compiled(TWO_FUNCTIONS);
    let engine = engine(quiet());
    for _ in 0..3 {
        run_with(&chunk, Some(&engine), ExecutionLimits::default()).unwrap();
    }
    assert_eq!(engine.profile(&chunk.functions[0].chunk).unwrap().calls, 9);
}

#[test]
fn loop_iterations_are_exact_and_attributed_to_the_running_function() {
    let chunk = compiled(LOOPER);
    let engine = engine(quiet());
    assert_eq!(
        run_with(&chunk, Some(&engine), ExecutionLimits::default()),
        Ok(Value::Number(15.0))
    );
    assert_eq!(
        engine.profile(&chunk.functions[0].chunk),
        Some(ProfileSnapshot {
            calls: 2,
            loop_iterations: 15
        }),
        "10 + 5 backward jumps"
    );
}

#[test]
fn a_loop_in_a_callee_is_not_charged_to_the_caller() {
    let source = "function inner(n) { var i = 0; while (i < n) { i = i + 1; } return i; } \
        function outer() { return inner(7); } outer()";
    let chunk = compiled(source);
    let engine = engine(quiet());
    run_with(&chunk, Some(&engine), ExecutionLimits::default()).unwrap();
    let by_name = |name: &str| {
        let index = chunk
            .functions
            .iter()
            .position(|template| template.name == name)
            .unwrap();
        engine.profile(&chunk.functions[index].chunk).unwrap()
    };
    assert_eq!(by_name("inner").loop_iterations, 7);
    assert_eq!(by_name("outer").loop_iterations, 0);
}

#[test]
fn top_level_loops_are_not_profiled() {
    let chunk = compiled("var i = 0; while (i < 100) { i = i + 1; } i");
    let engine = engine(TierPolicy {
        promote_after_loop_iterations: 1,
        ..TierPolicy::default()
    });
    assert_eq!(
        run_with(&chunk, Some(&engine), ExecutionLimits::default()),
        Ok(Value::Number(100.0))
    );
    assert_eq!(engine.tracked_functions(), 0);
    assert!(engine.take_tier_up_requests().is_empty());
}

#[test]
fn closures_are_profiled_even_though_they_are_never_optimized() {
    let source = "function make() { var n = 1; return (a) => a + n; } \
        var add = make(); add(1) + add(2) + add(3)";
    let chunk = compiled(source);
    let engine = engine(TierPolicy {
        promote_after_calls: 2,
        ..TierPolicy::default()
    });
    assert_eq!(
        run_with(&chunk, Some(&engine), ExecutionLimits::default()),
        Ok(Value::Number(9.0))
    );
    let requests = engine.take_tier_up_requests();
    assert!(
        requests
            .iter()
            .any(|request| request.reason == TierUpReason::HotCall),
        "the arrow function became hot"
    );
    assert_eq!(engine.stats().compiled, 0, "captures are never compiled");
}

// ------------------------------------------------------- tier-up requests

#[test]
fn a_call_threshold_requests_tier_up_exactly_once() {
    let chunk = compiled(TWO_FUNCTIONS);
    let engine = engine(TierPolicy {
        promote_after_calls: 2,
        promote_after_loop_iterations: 0,
        ..TierPolicy::default()
    });
    run_with(&chunk, Some(&engine), ExecutionLimits::default()).unwrap();
    let requests = engine.take_tier_up_requests();
    assert_eq!(requests.len(), 1, "only f reached 2 calls: {requests:?}");
    assert_eq!(requests[0].function, "f");
    assert_eq!(requests[0].reason, TierUpReason::HotCall);
    assert_eq!(requests[0].count, 2);
    // f is called a third time: no second request, and the counter stays put.
    assert_eq!(engine.profile(&chunk.functions[0].chunk).unwrap().calls, 2);
    assert!(engine.take_tier_up_requests().is_empty(), "drained");
    assert_eq!(engine.stats().tier_up_requests, 1);
}

#[test]
fn a_loop_threshold_requests_tier_up_and_compiles_on_the_next_call() {
    let chunk = compiled(
        "function f(n) { var i = 0; while (i < n) { i = i + 1; } return i; } \
         var first = f(10); var second = f(1); first + second",
    );
    let engine = engine(TierPolicy {
        promote_after_calls: 0,
        promote_after_loop_iterations: 8,
        ..TierPolicy::default()
    });
    assert_eq!(
        run_with(&chunk, Some(&engine), ExecutionLimits::default()),
        Ok(Value::Number(11.0))
    );
    let requests = engine.take_tier_up_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].reason, TierUpReason::HotLoop);
    assert_eq!(requests[0].count, 8);
    // The hot loop did not switch tiers mid-run; the second call compiled it.
    assert_eq!(engine.stats().compiled, 1);
    assert_eq!(
        engine
            .profile(&chunk.functions[0].chunk)
            .unwrap()
            .loop_iterations,
        8,
        "the counter is bounded at its threshold"
    );
}

#[test]
fn requests_name_the_function_and_its_key() {
    let chunk = compiled(TWO_FUNCTIONS);
    let engine = engine(TierPolicy {
        promote_after_calls: 1,
        ..TierPolicy::default()
    });
    run_with(&chunk, Some(&engine), ExecutionLimits::default()).unwrap();
    let requests = engine.take_tier_up_requests();
    let names: Vec<&str> = requests.iter().map(|r| r.function.as_str()).collect();
    assert_eq!(names, ["f", "g"], "in the order they became hot");
    assert_ne!(requests[0].key, requests[1].key);
    assert_eq!(requests[0].key.generation(), 0);
}

#[test]
fn requests_are_deterministic_across_runs_and_recompiles() {
    let observe = || {
        let chunk = compiled(LOOPER);
        let engine = engine(TierPolicy {
            promote_after_calls: 2,
            promote_after_loop_iterations: 12,
            ..TierPolicy::default()
        });
        run_with(&chunk, Some(&engine), ExecutionLimits::default()).unwrap();
        engine
            .take_tier_up_requests()
            .into_iter()
            .map(|r: TierUpRequest| (r.function, r.reason, r.count))
            .collect::<Vec<_>>()
    };
    let first = observe();
    assert_eq!(first, observe());
    assert_eq!(
        first,
        [
            ("f".to_owned(), TierUpReason::HotCall, 2),
            ("f".to_owned(), TierUpReason::HotLoop, 12)
        ]
    );
}

#[test]
fn a_zero_threshold_disables_that_trigger() {
    let chunk = compiled(LOOPER);
    let engine = engine(TierPolicy {
        promote_after_calls: 0,
        promote_after_loop_iterations: 0,
        ..TierPolicy::default()
    });
    run_with(&chunk, Some(&engine), ExecutionLimits::default()).unwrap();
    assert!(engine.take_tier_up_requests().is_empty());
    let snapshot = engine.profile(&chunk.functions[0].chunk).unwrap();
    assert_eq!(
        snapshot,
        ProfileSnapshot::default(),
        "disabled counters do not count"
    );
}

// ------------------------------------------------------------------ bounds

#[test]
fn tracking_and_pending_requests_are_bounded() {
    let source = "function a() { return 1; } function b() { return 2; } \
        function c() { return 3; } function d() { return 4; } a() + b() + c() + d()";
    let chunk = compiled(source);
    let tracked = engine(TierPolicy {
        max_tracked_functions: 2,
        ..quiet()
    });
    run_with(&chunk, Some(&tracked), ExecutionLimits::default()).unwrap();
    assert_eq!(tracked.tracked_functions(), 2);

    let pending = engine(TierPolicy {
        promote_after_calls: 1,
        max_pending_requests: 2,
        ..TierPolicy::default()
    });
    run_with(&chunk, Some(&pending), ExecutionLimits::default()).unwrap();
    assert_eq!(pending.take_tier_up_requests().len(), 2, "queue holds two");
    let stats = pending.stats();
    assert_eq!(stats.tier_up_requests, 4);
    assert_eq!(stats.dropped_requests, 2);
}

// -------------------------------------------------- disabled / unavailable

#[test]
fn a_disabled_engine_records_nothing() {
    let chunk = compiled(LOOPER);
    let engine = engine(TierPolicy::disabled());
    assert_eq!(
        run_with(&chunk, Some(&engine), ExecutionLimits::default()),
        Ok(Value::Number(15.0))
    );
    assert_eq!(engine.tracked_functions(), 0);
    assert!(engine.take_tier_up_requests().is_empty());
    assert!(engine.profile(&chunk.functions[0].chunk).is_none());
    assert_eq!(engine.stats(), js::jit::JitStats::default());
}

#[test]
fn no_engine_means_no_profiling_state() {
    let chunk = compiled(LOOPER);
    assert_eq!(
        run_with(&chunk, None, ExecutionLimits::default()),
        Ok(Value::Number(15.0))
    );
    assert!(Vm::new().jit_engine().is_none());
}

// ------------------------------------------------------ semantics preserved

#[test]
fn profiling_does_not_change_results() {
    for source in [
        TWO_FUNCTIONS,
        LOOPER,
        "function f(a, b) { return a + b; } f('x', 1) + f(1, 2)",
        "function f(a) { try { return a(); } catch (e) { return 'caught'; } } f(1) + f(function () { return 'ok'; })",
        "function f(n) { return n <= 1 ? 1 : n * f(n - 1); } f(6)",
    ] {
        let chunk = compiled(source);
        let baseline = run_with(&chunk, None, ExecutionLimits::default());
        let profiled = run_with(
            &chunk,
            Some(&engine(TierPolicy {
                promote_after_calls: 1,
                promote_after_loop_iterations: 1,
                ..TierPolicy::default()
            })),
            ExecutionLimits::default(),
        );
        assert_eq!(format!("{profiled:?}"), format!("{baseline:?}"), "{source}");
    }
}

#[test]
fn execution_limits_are_unchanged_by_profiling() {
    let chunk = compiled(LOOPER);
    let policy = TierPolicy {
        promote_after_calls: 1,
        promote_after_loop_iterations: 1,
        ..TierPolicy::default()
    };
    // Step limit, at the exact boundary.
    let steps = |n| ExecutionLimits {
        step_limit: n,
        ..ExecutionLimits::default()
    };
    let minimal = (1u64..10_000)
        .find(|n| run_with(&chunk, None, steps(*n)).is_ok())
        .unwrap();
    for n in [minimal - 1, minimal, minimal + 1] {
        assert_eq!(
            run_with(&chunk, Some(&engine(policy)), steps(n)),
            run_with(&chunk, None, steps(n)),
            "step limit {n}"
        );
    }
    // Loop iteration limit.
    let loops = ExecutionLimits {
        loop_iteration_limit: 12,
        ..ExecutionLimits::default()
    };
    let error = run_with(&chunk, Some(&engine(policy)), loops).unwrap_err();
    assert_eq!(error.category, JsErrorCategory::Limit);
    assert_eq!(Err(error), run_with(&chunk, None, loops));
    // Call depth.
    let shallow = ExecutionLimits {
        call_depth_limit: 1,
        ..ExecutionLimits::default()
    };
    assert_eq!(
        run_with(&chunk, Some(&engine(policy)), shallow),
        run_with(&chunk, None, shallow)
    );
}

#[test]
fn counters_survive_an_error_without_changing_it() {
    let chunk =
        compiled("function f(n) { var i = 0; while (i < n) { i = i + 1; } missing(); } f(5)");
    let engine = engine(quiet());
    let profiled = run_with(&chunk, Some(&engine), ExecutionLimits::default());
    assert_eq!(profiled, run_with(&chunk, None, ExecutionLimits::default()));
    assert_eq!(
        engine
            .profile(&chunk.functions[0].chunk)
            .unwrap()
            .loop_iterations,
        5
    );
}

// ------------------------------------------------------------------ realm

#[test]
fn a_realm_is_configured_through_its_policy() {
    let mut realm = Realm::new();
    realm.set_jit_policy(TierPolicy {
        promote_after_calls: 3,
        promote_after_loop_iterations: 0,
        ..TierPolicy::default()
    });
    let result = realm.evaluate_script(
        "function f(a) { return a + 1; } var s = 0; var i = 0; \
         while (i < 5) { s = s + f(i); i = i + 1; } s",
    );
    assert_eq!(result, Ok(Value::Number(15.0)));
    let engine = realm.jit_engine().unwrap().clone();
    let requests = engine.take_tier_up_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].function, "f");
    assert_eq!(requests[0].count, 3);

    // Replacing the policy replaces the engine and restarts the counters.
    realm.set_jit_policy(TierPolicy::disabled());
    let disabled = realm.jit_engine().unwrap().clone();
    assert_eq!(realm.evaluate_script("f(1)"), Ok(Value::Number(2.0)));
    assert_eq!(disabled.tracked_functions(), 0);
}

// ---------------------------------------------------------------- overhead

/// Measures profiling overhead. Timing is machine-dependent, so this only
/// prints; it never asserts on time. Run it with:
/// `cargo test -p js --release --test jit_profiling overhead -- --ignored --nocapture`
#[test]
#[ignore = "timing is machine-dependent; run manually"]
fn overhead_report() {
    use std::time::Instant;
    let chunk = compiled(
        "function f(n) { var i = 0; while (i < n) { i = i + 1; } return i; } \
         var t = 0; var k = 0; while (k < 200) { t = t + f(1000); k = k + 1; } t",
    );
    let limits = ExecutionLimits {
        step_limit: u64::MAX,
        loop_iteration_limit: u64::MAX,
        ..ExecutionLimits::default()
    };
    let time = |engine: Option<&JitEngine>| {
        let start = Instant::now();
        for _ in 0..5 {
            run_with(&chunk, engine, limits).unwrap();
        }
        start.elapsed()
    };
    let none = time(None);
    let disabled = time(Some(&engine(TierPolicy::disabled())));
    let profiling = time(Some(&engine(quiet())));
    println!("no engine: {none:?}\nprofiling off: {disabled:?}\nprofiling on: {profiling:?}");
}
