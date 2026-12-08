//! Tests for tier selection, the compiled-code cache, and VM integration
//! (issue #494).
//!
//! No native backend exists yet, so `Straight` below plays one: it executes
//! the lowered IR of straight-line numeric functions and reports the VM's
//! step count. Everything else is the real engine, cache, and VM.

use js::ast::BinaryOperator;
use js::bytecode::{Chunk, compile};
use js::jit::{
    ArtifactState, BackendOutcome, CallRequest, CompiledArtifact, ExecutionTier, IrOp, JitEngine,
    OptimizedBackend, Terminator, TierInput, TierPolicy, lower_function,
};
use js::runtime::ExecutionLimits;
use js::{JsErrorCategory, Realm, Value, Vm, parse};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A test backend: single-block functions over numbers.
struct Straight;

impl OptimizedBackend for Straight {
    fn run(&self, artifact: &CompiledArtifact, request: &CallRequest<'_>) -> BackendOutcome {
        if !artifact.validity.is_valid() || artifact.ir.blocks.len() != 1 {
            return BackendOutcome::Declined;
        }
        let steps = artifact.ir.deopt_sites.len() as u64;
        if steps > request.steps_available {
            return BackendOutcome::Declined;
        }
        let mut values = vec![None::<f64>; artifact.ir.value_count as usize];
        let mut locals = vec![None::<f64>; artifact.ir.locals.len()];
        let block = &artifact.ir.blocks[0];
        for inst in &block.insts {
            let number = |id: js::jit::ValueId, values: &[Option<f64>]| values[id.0 as usize];
            let produced = match &inst.op {
                IrOp::Constant(js::jit::Constant::Number(n)) => Some(*n),
                IrOp::Argument(index) => match request.arguments.get(usize::from(*index)) {
                    Some(Value::Number(n)) => Some(*n),
                    _ => return BackendOutcome::Declined,
                },
                IrOp::DeclareLocal(local) => {
                    locals[local.0 as usize] = None;
                    None
                }
                IrOp::InitLocal { local, value } | IrOp::StoreLocal { local, value } => {
                    locals[local.0 as usize] = number(*value, &values);
                    None
                }
                IrOp::LoadLocal(local) => match locals[local.0 as usize] {
                    Some(n) => Some(n),
                    None => return BackendOutcome::Declined,
                },
                IrOp::Binary { op, lhs, rhs } => {
                    let (Some(l), Some(r)) = (number(*lhs, &values), number(*rhs, &values)) else {
                        return BackendOutcome::Declined;
                    };
                    Some(match op {
                        BinaryOperator::Add => l + r,
                        BinaryOperator::Subtract => l - r,
                        BinaryOperator::Multiply => l * r,
                        _ => return BackendOutcome::Declined,
                    })
                }
                _ => return BackendOutcome::Declined,
            };
            if let (Some(result), Some(n)) = (inst.result, produced) {
                values[result.0 as usize] = Some(n);
            }
        }
        let Terminator::Return(id) = block.terminator else {
            return BackendOutcome::Declined;
        };
        match values[id.0 as usize] {
            Some(n) => BackendOutcome::Completed {
                result: Ok(Value::Number(n)),
                steps,
                loop_iterations: 0,
            },
            None => BackendOutcome::Declined,
        }
    }
}

fn engine(promote_after_calls: u64) -> JitEngine {
    JitEngine::with_backend(
        TierPolicy {
            promote_after_calls,
            ..TierPolicy::default()
        },
        Arc::new(Straight),
    )
}

fn compiled(source: &str) -> Chunk {
    compile(&parse(source).unwrap()).unwrap()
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

const HOT_LOOP: &str = "function f(a, b) { return a * b + 1; } \
    let s = 0; let i = 0; while (i < 10) { s = s + f(i, 2); i = i + 1; } s";

// ------------------------------------------------------------------ policy

#[test]
fn the_policy_table_selects_one_tier_per_state() {
    let policy = TierPolicy {
        promote_after_calls: 3,
        ..TierPolicy::default()
    };
    let select = |bytecode_available, calls, artifact| {
        let decision = policy.select(TierInput {
            bytecode_available,
            calls,
            loop_iterations: 0,
            artifact,
        });
        (decision.tier, decision.compile)
    };
    use ArtifactState::{Missing, Rejected, Valid};
    assert_eq!(
        select(false, 99, Valid),
        (ExecutionTier::Interpreter, false)
    );
    assert_eq!(select(true, 1, Valid), (ExecutionTier::Optimized, false));
    assert_eq!(select(true, 99, Rejected), (ExecutionTier::Baseline, false));
    assert_eq!(select(true, 2, Missing), (ExecutionTier::Baseline, false));
    assert_eq!(select(true, 3, Missing), (ExecutionTier::Optimized, true));
}

#[test]
fn the_policy_matches_what_automatic_mode_does_for_bytecode_support() {
    // Bytecode available: the VM runs it (baseline or above).
    let supported = "function f() { return 1; } f()";
    assert!(compile(&parse(supported).unwrap()).is_ok());
    // Not available: Automatic mode uses the interpreter, which is exactly
    // the policy's `Interpreter` row. (A function declared in a `switch` case
    // is one of the few constructs the compiler still rejects; the
    // interpreter rejects `switch` too, so both report the same outcome.)
    let unsupported = "function outer() { switch (1) { case 1: function inner() { return 1; } return inner(); } } outer()";
    let error = compile(&parse(unsupported).unwrap()).unwrap_err();
    assert!(error.is_unsupported());
    assert_eq!(
        js::eval_with_mode(unsupported, js::ExecutionMode::Automatic),
        js::eval_with_mode(unsupported, js::ExecutionMode::Interpreter)
    );
}

#[test]
fn hot_functions_compile_once_and_are_reused() {
    let chunk = compiled(HOT_LOOP);
    let engine = engine(3);
    let baseline = run_with(&chunk, None, ExecutionLimits::default());
    let optimized = run_with(&chunk, Some(&engine), ExecutionLimits::default());
    assert_eq!(optimized, baseline);
    assert_eq!(optimized, Ok(Value::Number(100.0)));

    let stats = engine.stats();
    assert_eq!(stats.compiled, 1, "built exactly once");
    assert_eq!(stats.optimized_calls, 8, "calls 3..=10 ran optimized");
    assert_eq!(
        stats.cache_hits, 7,
        "every call after the compiling one hit"
    );
    assert_eq!(stats.declined_calls, 0);

    // A second execution of the same compiled chunk reuses the artifact.
    assert_eq!(
        run_with(&chunk, Some(&engine), ExecutionLimits::default()),
        baseline
    );
    assert_eq!(engine.stats().compiled, 1);
    assert_eq!(engine.stats().optimized_calls, 18);
    assert_eq!(
        engine.tier_for(&chunk.functions[0]),
        ExecutionTier::Optimized
    );
}

#[test]
fn recompiling_source_gets_a_new_key() {
    let engine = engine(1);
    let first = compiled(HOT_LOOP);
    let second = compiled(HOT_LOOP);
    run_with(&first, Some(&engine), ExecutionLimits::default()).unwrap();
    let key_a = engine.artifact(&first.functions[0].chunk).unwrap().key;
    run_with(&second, Some(&engine), ExecutionLimits::default()).unwrap();
    let key_b = engine.artifact(&second.functions[0].chunk).unwrap().key;
    assert_ne!(key_a, key_b);
    assert_eq!(engine.stats().compiled, 2);
}

#[test]
fn cold_functions_stay_in_the_baseline_vm() {
    let chunk = compiled(HOT_LOOP);
    let engine = engine(1_000);
    assert_eq!(
        run_with(&chunk, Some(&engine), ExecutionLimits::default()),
        Ok(Value::Number(100.0))
    );
    assert_eq!(engine.stats().compiled, 0);
    assert_eq!(
        engine.tier_for(&chunk.functions[0]),
        ExecutionTier::Baseline
    );
}

#[test]
fn rejected_functions_are_remembered_and_not_retried() {
    let source = "function f(o) { return o.x + 1; } let s = 0; let i = 0; \
        while (i < 5) { s = s + f({ x: i }); i = i + 1; } s";
    let chunk = compiled(source);
    let engine = engine(1);
    assert_eq!(
        run_with(&chunk, Some(&engine), ExecutionLimits::default()),
        run_with(&chunk, None, ExecutionLimits::default())
    );
    let stats = engine.stats();
    assert_eq!((stats.compiled, stats.rejected), (0, 1), "lowered once");
    let reason = engine.rejection(&chunk.functions[0].chunk).unwrap();
    assert!(reason.is_unsupported());
    assert_eq!(
        engine.tier_for(&chunk.functions[0]),
        ExecutionTier::Baseline
    );
}

#[test]
fn the_cache_is_bounded() {
    let engine = JitEngine::with_backend(
        TierPolicy {
            promote_after_calls: 1,
            max_tracked_functions: 1,
            ..TierPolicy::default()
        },
        Arc::new(Straight),
    );
    let source = "function f(a) { return a + 1; } function g(a) { return a + 2; } f(1) + g(1)";
    let chunk = compiled(source);
    assert_eq!(
        run_with(&chunk, Some(&engine), ExecutionLimits::default()),
        Ok(Value::Number(5.0))
    );
    assert_eq!(engine.stats().compiled, 1, "only one function is tracked");
}

#[test]
fn engines_do_not_share_artifacts() {
    let chunk = compiled(HOT_LOOP);
    let a = engine(1);
    let b = engine(1);
    run_with(&chunk, Some(&a), ExecutionLimits::default()).unwrap();
    assert!(a.artifact(&chunk.functions[0].chunk).is_some());
    assert!(b.artifact(&chunk.functions[0].chunk).is_none());
}

// ------------------------------------------------------------ invalidation

#[test]
fn invalidating_a_function_retires_its_artifact_and_it_is_rebuilt() {
    let chunk = compiled(HOT_LOOP);
    let engine = engine(2);
    run_with(&chunk, Some(&engine), ExecutionLimits::default()).unwrap();
    let old = engine.artifact(&chunk.functions[0].chunk).unwrap();
    assert!(old.validity.is_valid());

    assert!(engine.invalidate(&chunk.functions[0].chunk));
    assert!(!old.validity.is_valid(), "running code sees the retirement");
    assert!(engine.artifact(&chunk.functions[0].chunk).is_none());
    assert_eq!(engine.stats().invalidations, 1);
    assert!(
        !engine.invalidate(&chunk.functions[0].chunk),
        "nothing left"
    );

    let before = engine.stats().compiled;
    assert_eq!(
        run_with(&chunk, Some(&engine), ExecutionLimits::default()),
        Ok(Value::Number(100.0))
    );
    assert_eq!(
        engine.stats().compiled,
        before + 1,
        "rebuilt after retirement"
    );
    let new = engine.artifact(&chunk.functions[0].chunk).unwrap();
    assert!(new.validity.is_valid());
    assert!(!Arc::ptr_eq(&old, &new));
}

#[test]
fn external_invalidation_of_an_artifact_is_noticed_on_the_next_call() {
    let chunk = compiled(HOT_LOOP);
    let engine = engine(2);
    run_with(&chunk, Some(&engine), ExecutionLimits::default()).unwrap();
    let artifact = engine.artifact(&chunk.functions[0].chunk).unwrap();
    // Something that holds the validity flag (a guard) retires the code.
    artifact.validity.invalidate();
    assert!(
        engine.artifact(&chunk.functions[0].chunk).is_none(),
        "an invalid artifact is never handed out"
    );
    assert_eq!(
        engine.tier_for(&chunk.functions[0]),
        ExecutionTier::Optimized,
        "the next call rebuilds it"
    );
    assert_eq!(
        run_with(&chunk, Some(&engine), ExecutionLimits::default()),
        Ok(Value::Number(100.0))
    );
    assert_eq!(engine.stats().invalidations, 1);
    assert!(
        engine
            .artifact(&chunk.functions[0].chunk)
            .unwrap()
            .validity
            .is_valid()
    );
}

#[test]
fn invalidate_all_starts_a_new_generation() {
    let chunk = compiled(HOT_LOOP);
    let engine = engine(1);
    run_with(&chunk, Some(&engine), ExecutionLimits::default()).unwrap();
    let old = engine.artifact(&chunk.functions[0].chunk).unwrap();
    assert_eq!(old.key.generation(), 0);
    engine.invalidate_all();
    assert_eq!(engine.generation(), 1);
    assert!(!old.validity.is_valid());
    assert!(engine.artifact(&chunk.functions[0].chunk).is_none());
    run_with(&chunk, Some(&engine), ExecutionLimits::default()).unwrap();
    let new = engine.artifact(&chunk.functions[0].chunk).unwrap();
    assert_eq!(new.key.generation(), 1);
    assert_ne!(old.key, new.key);
}

// ----------------------------------------------- behavior stays identical

#[test]
fn optimized_and_baseline_results_match_across_programs() {
    for source in [
        HOT_LOOP,
        "function f(a, b) { return a + b; } f('x', 1) + f(1, 2) + f(3, 4)",
        "function f(a) { return a - 1; } f() + f(undefined)",
        "function f(a, b) { let t = a * b; t = t + 1; return t; } f(2, 3) + f(4, 5) + f(6, 7)",
        "function f(a, b) { if (a < b) { return a; } return b; } f(1, 2) + f(5, 3)",
        "function f(a, b) { return a + b; } let r = 0; try { r = f(1, 2) + g(); } catch (e) { r = 'caught'; } r",
    ] {
        let chunk = compiled(source);
        let baseline = run_with(&chunk, None, ExecutionLimits::default());
        let optimized = run_with(&chunk, Some(&engine(1)), ExecutionLimits::default());
        // `NaN != NaN`, so compare the printed results.
        assert_eq!(
            format!("{optimized:?}"),
            format!("{baseline:?}"),
            "{source}"
        );
    }
}

#[test]
fn declined_calls_run_in_the_vm_unchanged() {
    let source = "function f(a, b) { return a + b; } f('x', 1) + f('y', 2)";
    let chunk = compiled(source);
    let engine = engine(1);
    assert_eq!(
        run_with(&chunk, Some(&engine), ExecutionLimits::default()),
        Ok(Value::String("x1y2".into()))
    );
    assert_eq!(engine.stats().declined_calls, 2);
    assert_eq!(engine.stats().optimized_calls, 0);
}

#[test]
fn step_limits_are_charged_identically_in_both_tiers() {
    let chunk = compiled(HOT_LOOP);
    let limits = |steps| ExecutionLimits {
        step_limit: steps,
        ..ExecutionLimits::default()
    };
    let minimal = (1u64..2_000)
        .find(|steps| run_with(&chunk, None, limits(*steps)).is_ok())
        .expect("a finite step limit succeeds");
    for steps in [minimal - 1, minimal, minimal + 1] {
        let engine = engine(3);
        assert_eq!(
            run_with(&chunk, Some(&engine), limits(steps)),
            run_with(&chunk, None, limits(steps)),
            "step limit {steps}"
        );
        if steps >= minimal {
            assert!(
                engine.stats().optimized_calls > 0,
                "optimized path was used"
            );
        }
    }
    let error = run_with(&chunk, Some(&engine(3)), limits(minimal - 1)).unwrap_err();
    assert_eq!(error.category, JsErrorCategory::Limit);
}

#[test]
fn loop_and_call_depth_limits_still_apply() {
    let chunk = compiled(HOT_LOOP);
    let loops = ExecutionLimits {
        loop_iteration_limit: 4,
        ..ExecutionLimits::default()
    };
    assert_eq!(
        run_with(&chunk, Some(&engine(1)), loops),
        run_with(&chunk, None, loops)
    );
    assert_eq!(
        run_with(&chunk, None, loops).unwrap_err().category,
        JsErrorCategory::Limit
    );
    let shallow = ExecutionLimits {
        call_depth_limit: 1,
        ..ExecutionLimits::default()
    };
    let engine = engine(1);
    let error = run_with(&chunk, Some(&engine), shallow).unwrap_err();
    assert_eq!(Err(error), run_with(&chunk, None, shallow));
    assert_eq!(engine.stats().optimized_calls, 0, "depth is checked first");
}

/// A backend that misreports its charges.
struct Overdraws;

impl OptimizedBackend for Overdraws {
    fn run(&self, _: &CompiledArtifact, request: &CallRequest<'_>) -> BackendOutcome {
        BackendOutcome::Completed {
            result: Ok(Value::Number(0.0)),
            steps: request.steps_available + 1,
            loop_iterations: 0,
        }
    }
}

#[test]
fn a_backend_cannot_overdraw_the_budget() {
    let chunk = compiled(HOT_LOOP);
    let engine = JitEngine::with_backend(
        TierPolicy {
            promote_after_calls: 1,
            ..TierPolicy::default()
        },
        Arc::new(Overdraws),
    );
    let error = run_with(&chunk, Some(&engine), ExecutionLimits::default()).unwrap_err();
    assert_eq!(error.category, JsErrorCategory::Limit);
    assert_eq!(error.message, "Script exceeded the evaluation step limit");
}

/// A backend whose calls fail with an error the script can catch.
struct Throws;

impl OptimizedBackend for Throws {
    fn run(&self, _: &CompiledArtifact, _: &CallRequest<'_>) -> BackendOutcome {
        BackendOutcome::Completed {
            result: Err(js::JsError::runtime("boom")),
            steps: 1,
            loop_iterations: 0,
        }
    }
}

#[test]
fn errors_from_optimized_calls_reach_script_handlers() {
    let source = "function f() { return 1; } let r = 0; try { f(); } catch (e) { r = 'caught'; } r";
    let chunk = compiled(source);
    let engine = JitEngine::with_backend(
        TierPolicy {
            promote_after_calls: 1,
            ..TierPolicy::default()
        },
        Arc::new(Throws),
    );
    assert_eq!(
        run_with(&chunk, Some(&engine), ExecutionLimits::default()),
        Ok(Value::String("caught".into()))
    );
    // Uncaught, the error keeps its category and message.
    let uncaught = compiled("function f() { return 1; } f()");
    let error = run_with(&uncaught, Some(&engine), ExecutionLimits::default()).unwrap_err();
    assert_eq!(error.category, JsErrorCategory::Runtime);
    assert_eq!(error.message, "boom");
}

#[test]
fn closures_with_captures_never_run_optimized() {
    let source = "function make() { let n = 1; return (a) => a + n; } \
        let add = make(); add(1) + add(2) + add(3)";
    let chunk = compiled(source);
    let engine = engine(1);
    assert_eq!(
        run_with(&chunk, Some(&engine), ExecutionLimits::default()),
        run_with(&chunk, None, ExecutionLimits::default())
    );
    assert_eq!(engine.stats().optimized_calls, 0);
}

// ----------------------------------------------------------- realm and host

#[test]
fn realm_scripts_use_the_engine_and_host_callbacks_stay_correct() {
    let host_calls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&host_calls);
    let mut realm = Realm::new();
    realm
        .register_global_function(
            "note",
            Arc::new(move |args: &[Value]| {
                seen.fetch_add(1, Ordering::SeqCst);
                Ok(args.first().cloned().unwrap_or(Value::Undefined))
            }),
        )
        .unwrap();
    let engine = engine(2);
    realm.set_jit_engine(Some(engine.clone()));
    assert!(realm.jit_engine().is_some());

    let script = "function f(a, b) { return a * b; } \
        var s = 0; var i = 0; while (i < 6) { s = s + note(f(i, 3)); i = i + 1; } s";
    assert_eq!(realm.evaluate_script(script), Ok(Value::Number(45.0)));
    assert_eq!(
        host_calls.load(Ordering::SeqCst),
        6,
        "host callbacks ran once each"
    );
    assert!(engine.stats().optimized_calls >= 4);

    // Realm state persists across scripts, with compiled code in use.
    assert_eq!(realm.evaluate_script("f(7, 6)"), Ok(Value::Number(42.0)));
    assert_eq!(realm.evaluate_script("s"), Ok(Value::Number(45.0)));
}

#[test]
fn resetting_a_realm_retires_compiled_code() {
    let mut realm = Realm::new();
    let engine = engine(1);
    realm.set_jit_engine(Some(engine.clone()));
    realm
        .evaluate_script("function f(a) { return a + 1; } f(1) + f(2)")
        .unwrap();
    assert!(engine.stats().compiled >= 1);
    let generation = engine.generation();
    realm.reset_script_state();
    assert_eq!(engine.generation(), generation + 1);
    assert_eq!(
        realm.evaluate_script("function f(a) { return a + 1; } f(1) + f(2)"),
        Ok(Value::Number(5.0))
    );
}

#[test]
fn lowering_a_template_matches_what_the_engine_caches() {
    let chunk = compiled(HOT_LOOP);
    let engine = engine(1);
    run_with(&chunk, Some(&engine), ExecutionLimits::default()).unwrap();
    let cached = engine.artifact(&chunk.functions[0].chunk).unwrap();
    assert_eq!(cached.ir, lower_function(&chunk.functions[0]).unwrap());
    cached.ir.verify().unwrap();
}
