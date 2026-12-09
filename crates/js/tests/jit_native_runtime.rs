#![cfg(feature = "native-backend")]
//! Production-runtime tests for the native backend: selection, fallback,
//! artifact lifetime, repeated execution, thread safety, and native/VM
//! differential behavior, all through the real engine, cache, and VM.

use js::bytecode::{Chunk, compile};
use js::jit::{
    BackendError, BackendReport, BackendRequest, Budget, CodeValidity, Exit, ExitReason, JitEngine,
    NativeBackend, TargetArch, TierPolicy, Unavailable, lower_function, select_backend,
};
use js::runtime::ExecutionLimits;
use js::{JsErrorCategory, Realm, Value, Vm, parse};
use std::sync::Arc;

fn compiled(source: &str) -> Chunk {
    compile(&parse(source).expect("parses")).expect("compiles")
}

fn portable() -> NativeBackend {
    NativeBackend::new(TargetArch::Portable).expect("portable target is supported")
}

fn engine_with(backend: &NativeBackend, promote_after_calls: u64) -> JitEngine {
    JitEngine::with_backend(
        TierPolicy {
            promote_after_calls,
            ..TierPolicy::default()
        },
        Arc::new(backend.clone()),
    )
}

fn run(
    chunk: &Chunk,
    engine: Option<&JitEngine>,
    limits: ExecutionLimits,
) -> Result<Value, js::JsError> {
    let mut vm = Vm::new();
    vm.set_jit_engine(engine.cloned());
    vm.execute_with_limits(chunk, limits)
}

fn defaults() -> ExecutionLimits {
    ExecutionLimits::default()
}

/// Functions the backend supports, each called repeatedly from a loop.
const PROGRAMS: &[&str] = &[
    "function f(a, b) { return a * b + 1; } \
     let s = 0; let i = 0; while (i < 20) { s = s + f(i, 2); i = i + 1; } s",
    "function f(n) { let t = 0; let k = 0; while (k < n) { t = t + k; k = k + 1; } return t; } \
     let s = 0; let i = 0; while (i < 20) { s = s + f(i); i = i + 1; } s",
    "function f(a) { return a % 3 === 0 ? a * 10 : a; } \
     let s = 0; let i = 0; while (i < 12) { s = s + f(i); i = i + 1; } s",
    "function f(a, b) { return a && b || -a; } \
     let s = 0; let i = 0; while (i < 15) { s = s + f(i % 2, i); i = i + 1; } s",
    "function f(a) { return typeof a + (a >>> 1); } \
     let s = ''; let i = 0; while (i < 8) { s = s + f(i * 3); i = i + 1; } s",
    "function f() { return 7; } let s = 0; let i = 0; while (i < 10) { s = s + f(); i = i + 1; } s",
];

// -------------------------------------------------------------- selection

#[test]
fn disabled_is_the_default_and_selects_nothing() {
    assert_eq!(BackendRequest::default(), BackendRequest::Disabled);
    let (backend, report) = select_backend(BackendRequest::Disabled);
    assert!(backend.is_none());
    assert!(!report.is_active());
    assert_eq!(report.unavailable, Some(Unavailable::NotRequested));
    assert!(report.diagnosis().contains("not requested"));
}

#[test]
fn auto_selects_a_supported_target_and_reports_it() {
    let (backend, report) = select_backend(BackendRequest::Auto);
    let backend = backend.expect("the portable target is always available");
    assert_eq!(backend.target(), TargetArch::Portable);
    assert!(TargetArch::Portable.is_supported());
    assert_eq!(report.selected, Some(TargetArch::Portable));
    assert_eq!(report.unavailable, None);
    assert!(report.diagnosis().contains("active"));
}

#[test]
fn an_unsupported_target_is_reported_not_substituted() {
    for target in [TargetArch::X86_64, TargetArch::Aarch64] {
        let (backend, report) = select_backend(BackendRequest::Target(target));
        assert!(backend.is_none(), "{target:?} has no adapter yet");
        assert_eq!(
            report.unavailable,
            Some(Unavailable::Backend(BackendError::UnsupportedTarget(
                target
            )))
        );
        let text = report.diagnosis();
        assert!(text.contains("unavailable") && text.contains("baseline VM"));
    }
}

#[test]
fn requests_parse_from_the_documented_values() {
    use BackendRequest::*;
    for (text, want) in [
        ("", Some(Disabled)),
        ("off", Some(Disabled)),
        ("OFF", Some(Disabled)),
        (" auto ", Some(Auto)),
        ("portable", Some(Target(TargetArch::Portable))),
        ("x86_64", Some(Target(TargetArch::X86_64))),
        ("arm64", Some(Target(TargetArch::Aarch64))),
        ("turbo", None),
    ] {
        assert_eq!(BackendRequest::parse(text), want, "{text:?}");
    }
}

#[test]
fn an_engine_without_an_available_backend_runs_the_vm() {
    let (engine, report) = JitEngine::with_requested_backend(
        TierPolicy {
            promote_after_calls: 1,
            ..TierPolicy::default()
        },
        BackendRequest::Target(TargetArch::X86_64),
    );
    assert!(!report.is_active());
    assert!(engine.backend().is_none());
    let chunk = compiled(PROGRAMS[0]);
    assert_eq!(
        run(&chunk, Some(&engine), defaults()),
        run(&chunk, None, defaults())
    );
    assert_eq!(engine.stats().optimized_calls, 0);
}

#[test]
fn a_realm_selects_the_backend_through_configuration() {
    let source = PROGRAMS[0];
    let mut realm = Realm::new();
    assert!(realm.jit_engine().is_none());
    realm.set_jit_policy(TierPolicy {
        promote_after_calls: 1,
        ..TierPolicy::default()
    });
    let policy_only = realm
        .jit_engine()
        .cloned()
        .expect("policy attaches an engine");

    let report: BackendReport = realm.set_jit_backend(BackendRequest::Disabled);
    assert!(!report.is_active());
    assert!(
        realm.jit_engine().is_some() && realm.jit_engine().unwrap().backend().is_none(),
        "disabled leaves the realm as it was"
    );
    drop(policy_only);

    let report = realm.set_jit_backend(BackendRequest::Target(TargetArch::Aarch64));
    assert!(!report.is_active());
    let baseline = realm.evaluate_script(source);
    assert_eq!(baseline, Ok(Value::Number(400.0)));
    realm.reset_script_state();

    let report = realm.set_jit_backend(BackendRequest::Auto);
    assert!(report.is_active());
    let engine = realm.jit_engine().expect("engine attached").clone();
    assert!(engine.backend().is_some());
    assert_eq!(realm.evaluate_script(source), baseline);
    assert!(engine.stats().optimized_calls > 0, "{:?}", engine.stats());
}

// ------------------------------------------------- native/VM differential

#[test]
fn native_results_match_the_vm_and_actually_run_natively() {
    for source in PROGRAMS {
        let chunk = compiled(source);
        let backend = portable();
        let engine = engine_with(&backend, 1);
        assert_eq!(
            run(&chunk, Some(&engine), defaults()),
            run(&chunk, None, defaults()),
            "{source}"
        );
        let stats = backend.stats();
        assert_eq!(stats.compiled, 1, "{source}: {stats:?}");
        assert!(stats.completed > 0, "{source}: {stats:?}");
        assert_eq!(engine.stats().optimized_calls, stats.completed);
    }
}

#[test]
fn step_limits_are_charged_exactly_like_the_vm() {
    for source in PROGRAMS {
        let chunk = compiled(source);
        let limits = |steps| ExecutionLimits {
            step_limit: steps,
            ..defaults()
        };
        let minimal = (1u64..20_000)
            .find(|steps| run(&chunk, None, limits(*steps)).is_ok())
            .expect("a finite limit succeeds");
        for steps in [minimal - 1, minimal, minimal + 1] {
            let backend = portable();
            let engine = engine_with(&backend, 1);
            let native = run(&chunk, Some(&engine), limits(steps));
            assert_eq!(
                native,
                run(&chunk, None, limits(steps)),
                "{source} @ {steps}"
            );
            if steps < minimal {
                assert_eq!(native.unwrap_err().category, JsErrorCategory::Limit);
            }
        }
    }
}

#[test]
fn loop_limits_are_charged_exactly_like_the_vm() {
    let source = PROGRAMS[1];
    let chunk = compiled(source);
    let limits = |loops| ExecutionLimits {
        loop_iteration_limit: loops,
        ..defaults()
    };
    let minimal = (1u64..2_000)
        .find(|loops| run(&chunk, None, limits(*loops)).is_ok())
        .expect("a finite limit succeeds");
    for loops in [minimal - 1, minimal, minimal + 1] {
        let backend = portable();
        let engine = engine_with(&backend, 1);
        assert_eq!(
            run(&chunk, Some(&engine), limits(loops)),
            run(&chunk, None, limits(loops)),
            "loop limit {loops}"
        );
        if loops >= minimal {
            assert!(backend.stats().completed > 0);
        }
    }
}

#[test]
fn a_call_that_would_overdraw_the_budget_is_left_to_the_vm() {
    let ir = lower_function(&compiled("function f(a) { return a + 1; }").functions[0]).unwrap();
    let code = portable().compile(&ir, CodeValidity::new()).unwrap();
    let args = [Value::Number(1.0)];
    let (exit, charge) = code
        .execute_charged(
            &args,
            1_000,
            Budget {
                steps: u64::MAX,
                loop_iterations: u64::MAX,
            },
        )
        .unwrap();
    assert_eq!(exit, Exit::Return(Value::Number(2.0)));
    assert!(charge.steps > 0);
    let (exit, _) = code
        .execute_charged(
            &args,
            1_000,
            Budget {
                steps: charge.steps - 1,
                loop_iterations: 0,
            },
        )
        .unwrap();
    assert!(matches!(
        exit,
        Exit::Deopt {
            reason: ExitReason::BudgetExhausted,
            ..
        }
    ));
}

// ------------------------------------------------------ values and effects

#[test]
fn objects_run_their_user_code_once_in_the_vm() {
    // `valueOf` is observable. Compiled code must hand the call back before
    // touching the object, so the VM runs it exactly as often as baseline.
    let source = "let count = 0; \
        function f(a) { return a * 3; } \
        let o = { valueOf: function () { count = count + 1; return 2; } }; \
        let s = 0; let i = 0; \
        while (i < 6) { f(o); s = s + f(i); i = i + 1; } \
        s + count * 1000";
    let chunk = compiled(source);
    let backend = portable();
    let engine = engine_with(&backend, 1);
    let native = run(&chunk, Some(&engine), defaults());
    assert_eq!(native, run(&chunk, None, defaults()));
    assert!(native.is_ok(), "{native:?}");
    let stats = backend.stats();
    assert!(stats.deopted > 0 && stats.completed > 0, "{stats:?}");
}

#[test]
fn thrown_values_and_operator_errors_come_from_the_vm() {
    let source = "function f(a, b) { return a ** b; } \
        let s = 0; let i = 0; \
        while (i < 5) { s = s + f(2, i); i = i + 1; } \
        function g(a) { return a * 2; } \
        let caught = 'none'; \
        try { g(Symbol('x')); } catch (e) { caught = e.name; } \
        s + caught";
    let chunk = compiled(source);
    let backend = portable();
    let engine = engine_with(&backend, 1);
    assert_eq!(
        run(&chunk, Some(&engine), defaults()),
        run(&chunk, None, defaults())
    );
    assert!(backend.stats().completed > 0);
}

#[test]
fn argument_identity_survives_a_native_call() {
    let source = "function pass(a) { return a; } \
        let o = { n: 1 }; let i = 0; let same = true; \
        while (i < 5) { same = same && pass(o) === o; i = i + 1; } same";
    let chunk = compiled(source);
    let backend = portable();
    let engine = engine_with(&backend, 1);
    assert_eq!(
        run(&chunk, Some(&engine), defaults()),
        Ok(Value::Boolean(true))
    );
    assert!(backend.stats().completed > 0);
}

// ------------------------------------------------------------- fallback

#[test]
fn functions_with_unsupported_instructions_decline_and_run_in_the_vm() {
    // Calls cross the VM/host boundary, so the backend rejects them even
    // though lowering accepts them: the function stays in the VM.
    let source = "function h(x) { return x + 1; } function f(g, v) { return g(v); } \n        let r = 0; let i = 0; \n        while (i < 5) { r = r + f(h, i); i = i + 1; } r";
    let chunk = compiled(source);
    let backend = portable();
    let engine = engine_with(&backend, 1);
    assert_eq!(
        run(&chunk, Some(&engine), defaults()),
        run(&chunk, None, defaults())
    );
    let stats = backend.stats();
    // `h` (no calls) runs natively; `f` (a call) is rejected once, remembered,
    // and declined on every call, so the VM ran it.
    assert_eq!(stats.compiled, 1, "{stats:?}");
    assert_eq!(stats.completed, 5, "{stats:?}");
    assert_eq!(
        stats.compile_failures, 1,
        "compiled once, not retried: {stats:?}"
    );
    assert_eq!(stats.declined, 5, "{stats:?}");
    assert!(matches!(
        stats.last_failure,
        Some(BackendError::UnsupportedInstruction { .. })
    ));
}

#[test]
fn a_full_code_budget_declines_before_any_work() {
    let chunk = compiled(PROGRAMS[0]);
    let backend = portable().with_memory_budget(8);
    let engine = engine_with(&backend, 1);
    assert_eq!(
        run(&chunk, Some(&engine), defaults()),
        run(&chunk, None, defaults())
    );
    let stats = backend.stats();
    assert_eq!(stats.completed, 0);
    assert!(matches!(
        stats.last_failure,
        Some(BackendError::OutOfCodeMemory { available: 8, .. })
    ));
    assert_eq!(backend.memory_available(), 8, "nothing was reserved");
}

#[test]
fn an_unsupported_instruction_is_an_error_not_a_panic() {
    let ir = lower_function(&compiled("function f(g) { return g(1); }").functions[0]).unwrap();
    assert!(matches!(
        portable().compile(&ir, CodeValidity::new()),
        Err(BackendError::UnsupportedInstruction { .. })
    ));
}

// ------------------------------------------------------- artifact lifetime

#[test]
fn code_lives_exactly_as_long_as_its_artifact() {
    let chunk = compiled(PROGRAMS[0]);
    let total = 1 << 20;
    let backend = portable().with_memory_budget(total);
    let engine = engine_with(&backend, 1);
    run(&chunk, Some(&engine), defaults()).unwrap();
    let held = total - backend.memory_available();
    assert!(held > 0, "the image is accounted for");

    let artifact = engine.artifact(&chunk.functions[0].chunk).unwrap();
    assert!(artifact.backend_data.is_set());
    // Invalidation stops the code immediately and the engine forgets it ...
    assert!(engine.invalidate(&chunk.functions[0].chunk));
    assert!(!artifact.validity.is_valid());
    // ... but the image is only freed once the last reference goes away.
    assert_eq!(total - backend.memory_available(), held);
    drop(artifact);
    assert_eq!(backend.memory_available(), total, "bytes returned");
}

#[test]
fn invalidated_artifacts_are_rebuilt_and_still_correct() {
    let chunk = compiled(PROGRAMS[0]);
    let backend = portable();
    let engine = engine_with(&backend, 1);
    let first = run(&chunk, Some(&engine), defaults());
    engine.invalidate_all();
    assert_eq!(run(&chunk, Some(&engine), defaults()), first);
    assert_eq!(backend.stats().compiled, 2, "recompiled after invalidation");
}

#[test]
fn dropping_the_engine_releases_all_code() {
    let total = 1 << 20;
    let backend = portable().with_memory_budget(total);
    {
        let engine = engine_with(&backend, 1);
        for source in PROGRAMS {
            let _ = run(&compiled(source), Some(&engine), defaults());
        }
        assert!(backend.memory_available() < total);
    }
    assert_eq!(backend.memory_available(), total);
}

#[test]
fn invalidated_code_never_runs_again() {
    let ir = lower_function(&compiled("function f(a) { return a; }").functions[0]).unwrap();
    let validity = CodeValidity::new();
    let code = portable().compile(&ir, validity.clone()).unwrap();
    let args = [Value::Number(4.0)];
    assert_eq!(
        code.execute(&args, 100),
        Ok(Exit::Return(Value::Number(4.0)))
    );
    validity.invalidate();
    assert_eq!(code.execute(&args, 100), Err(BackendError::Invalidated));
}

// ---------------------------------------------------- repeated and threaded

#[test]
fn repeated_execution_is_deterministic_and_compiles_once() {
    let source = "function f(a, b) { return (a * 31 + b) % 1000003; } \
        let h = 7; let i = 0; while (i < 3000) { h = f(h, i); i = i + 1; } h";
    let chunk = compiled(source);
    let expected = run(&chunk, None, defaults());
    for _ in 0..3 {
        let backend = portable();
        let engine = engine_with(&backend, 2);
        assert_eq!(run(&chunk, Some(&engine), defaults()), expected);
        let stats = backend.stats();
        assert_eq!(stats.compiled, 1);
        assert!(stats.completed >= 2990, "{stats:?}");
    }
}

#[test]
fn code_is_shareable_across_threads_and_invalidation_is_race_free() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<NativeBackend>();
    assert_send_sync::<js::jit::NativeCode>();

    let ir =
        lower_function(&compiled("function f(a, b) { return a * b + 1; }").functions[0]).unwrap();
    let validity = CodeValidity::new();
    let code = Arc::new(portable().compile(&ir, validity).unwrap());
    let workers: Vec<_> = (0..4)
        .map(|worker| {
            let code = Arc::clone(&code);
            std::thread::spawn(move || {
                let mut ran = 0u32;
                for i in 0..2_000 {
                    let args = [
                        Value::Number(f64::from(i)),
                        Value::Number(f64::from(worker)),
                    ];
                    match code.execute(&args, 1_000) {
                        Ok(Exit::Return(value)) => {
                            let want = f64::from(i) * f64::from(worker) + 1.0;
                            assert_eq!(value, Value::Number(want));
                            ran += 1;
                        }
                        Err(BackendError::Invalidated) => break,
                        other => panic!("unexpected {other:?}"),
                    }
                }
                ran
            })
        })
        .collect();
    std::thread::yield_now();
    code.invalidate();
    for worker in workers {
        worker.join().expect("no worker panicked");
    }
    assert_eq!(code.code_len(), 0, "image released");
    assert_eq!(code.execute(&[], 10), Err(BackendError::Invalidated));
}
