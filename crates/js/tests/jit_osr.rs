//! Tests for on-stack replacement of hot top-level loops.
//!
//! No native backend exists yet, so `Numeric` below plays an OSR-capable one:
//! it evaluates the lowered IR of numeric loops, charges exactly what the VM
//! would, and leaves optimized code through `OsrOutcome::Deopt` whenever it
//! meets something it does not run (a non-number, a call, an uninitialized
//! binding, or an exhausted budget). Everything else (counters, identity,
//! lowering, snapshotting, installing an exit, limits) is the real engine and
//! VM, compared against a VM with no engine attached.
//!
//! The benchmark at the bottom is `#[ignore]`d; see its documentation.

use js::ast::{BinaryOperator, UnaryOperator};
use js::bytecode::{Chunk, compile};
use js::jit::{
    BackendOutcome, CallRequest, CodeValidity, CompiledArtifact, Constant, DeoptReason, DeoptState,
    FrameContext, IrFunction, IrOp, JitEngine, LocalId, LoopKey, OptimizedBackend, OsrArtifact,
    OsrEntry, OsrOutcome, OsrRejection, RemainingBudget, RuntimeEnv, ScriptId, Terminator,
    TierPolicy,
};
use js::runtime::ExecutionLimits;
use js::{JsError, JsErrorCategory, Realm, Value, Vm, parse};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};

// ------------------------------------------------------------ test backend

#[derive(Clone, Copy, PartialEq, Debug)]
enum V {
    Undefined,
    Null,
    Bool(bool),
    Num(f64),
}

fn from_value(value: &Value) -> Option<V> {
    Some(match value {
        Value::Undefined => V::Undefined,
        Value::Null => V::Null,
        Value::Boolean(b) => V::Bool(*b),
        Value::Number(n) => V::Num(*n),
        _ => return None,
    })
}

fn to_value(v: V) -> Value {
    match v {
        V::Undefined => Value::Undefined,
        V::Null => Value::Null,
        V::Bool(b) => Value::Boolean(b),
        V::Num(n) => Value::Number(n),
    }
}

fn truthy(v: V) -> bool {
    match v {
        V::Undefined | V::Null => false,
        V::Bool(b) => b,
        V::Num(n) => n != 0.0 && !n.is_nan(),
    }
}

fn binary(op: BinaryOperator, left: V, right: V) -> Option<V> {
    use BinaryOperator::*;
    let (V::Num(l), V::Num(r)) = (left, right) else {
        return None;
    };
    Some(match op {
        Add => V::Num(l + r),
        Subtract => V::Num(l - r),
        Multiply => V::Num(l * r),
        Divide => V::Num(l / r),
        Remainder => V::Num(l % r),
        Less => V::Bool(l < r),
        LessEqual => V::Bool(l <= r),
        Greater => V::Bool(l > r),
        GreaterEqual => V::Bool(l >= r),
        Equal | StrictEqual => V::Bool(l == r),
        NotEqual | StrictNotEqual => V::Bool(l != r),
        _ => return None,
    })
}

/// Number of bytecode instructions in each block: every reachable offset
/// from the block's start up to the next block's start has a safe point.
fn block_steps(ir: &IrFunction) -> Vec<u64> {
    let mut starts: Vec<usize> = ir.blocks.iter().map(|block| block.start_offset).collect();
    starts.sort_unstable();
    ir.blocks
        .iter()
        .map(|block| {
            let end = starts
                .iter()
                .copied()
                .find(|start| *start > block.start_offset)
                .unwrap_or(usize::MAX);
            let first = ir
                .deopt_sites
                .partition_point(|site| site.bytecode_offset < block.start_offset);
            let last = ir
                .deopt_sites
                .partition_point(|site| site.bytecode_offset < end);
            (last - first) as u64
        })
        .collect()
}

#[derive(Default)]
struct Numeric;

impl OptimizedBackend for Numeric {
    fn run(&self, _: &CompiledArtifact, _: &CallRequest<'_>) -> BackendOutcome {
        BackendOutcome::Declined
    }

    fn enter_loop(&self, artifact: &OsrArtifact, entry: &OsrEntry) -> OsrOutcome {
        let ir = &artifact.ir;
        let state = &entry.state;
        // Honour handlers or decline: this backend has none to honour.
        if !artifact.validity.is_valid() || !state.handlers.is_empty() {
            return OsrOutcome::Declined;
        }
        let Some(mut block_index) = ir
            .blocks
            .iter()
            .position(|block| block.start_offset == entry.key.header)
        else {
            return OsrOutcome::Declined;
        };
        let Some(site) = ir.deopt_site(entry.key.header) else {
            return OsrOutcome::Declined;
        };
        let frame = &state.frames[0];
        let mut locals: Vec<Option<V>> = vec![None; ir.locals.len()];
        for (planned, actual) in site.scopes.iter().zip(&frame.scopes) {
            for (local, slot) in planned.iter().zip(actual) {
                if let Some(local) = local {
                    locals[local.0 as usize] = match &slot.value {
                        Some(value) => match from_value(value) {
                            Some(v) => Some(v),
                            None => return OsrOutcome::Declined,
                        },
                        None => None,
                    };
                }
            }
        }
        let mut params = Vec::new();
        for value in &state.stack {
            match from_value(value) {
                Some(v) => params.push(v),
                None => return OsrOutcome::Declined,
            }
        }
        let steps_of = block_steps(ir);
        let mut values = vec![V::Undefined; ir.value_count as usize];
        let budget = state.budget;
        let (mut steps, mut loops) = (budget.steps, budget.loop_iterations);
        let mut undo: Vec<(usize, Option<V>)> = Vec::new();

        loop {
            let block = &ir.blocks[block_index];
            for (id, v) in block.params.iter().zip(&params) {
                values[id.0 as usize] = *v;
            }
            let leave = |params: &[V], locals: &[Option<V>], steps: u64, loops: u64| {
                OsrOutcome::Deopt(exit_state(
                    artifact,
                    entry,
                    block_index,
                    params,
                    locals,
                    RemainingBudget {
                        steps,
                        loop_iterations: loops,
                        call_depth_limit: budget.call_depth_limit,
                    },
                ))
            };
            if steps < steps_of[block_index] {
                return leave(&params, &locals, steps, loops);
            }
            undo.clear();
            let mut failed = false;
            for inst in &block.insts {
                let produced = match &inst.op {
                    IrOp::Constant(Constant::Undefined) => Some(V::Undefined),
                    IrOp::Constant(Constant::Null) => Some(V::Null),
                    IrOp::Constant(Constant::Boolean(b)) => Some(V::Bool(*b)),
                    IrOp::Constant(Constant::Number(n)) => Some(V::Num(*n)),
                    IrOp::LoadLocal(local) => locals[local.0 as usize],
                    IrOp::DeclareLocal(local) => {
                        undo.push((local.0 as usize, locals[local.0 as usize]));
                        locals[local.0 as usize] = None;
                        Some(V::Undefined)
                    }
                    IrOp::InitLocal { local, value } | IrOp::StoreLocal { local, value } => {
                        undo.push((local.0 as usize, locals[local.0 as usize]));
                        locals[local.0 as usize] = Some(values[value.0 as usize]);
                        Some(V::Undefined)
                    }
                    IrOp::Binary { op, lhs, rhs } => {
                        binary(*op, values[lhs.0 as usize], values[rhs.0 as usize])
                    }
                    IrOp::Unary {
                        op: UnaryOperator::Not,
                        operand,
                    } => Some(V::Bool(!truthy(values[operand.0 as usize]))),
                    _ => None,
                };
                match produced {
                    Some(v) => {
                        if let Some(result) = inst.result {
                            values[result.0 as usize] = v;
                        }
                    }
                    None => {
                        failed = true;
                        break;
                    }
                }
            }
            if failed {
                for (local, old) in undo.drain(..).rev() {
                    locals[local] = old;
                }
                return leave(&params, &locals, steps, loops);
            }
            let next = |edge: &js::jit::Edge| -> (usize, Vec<V>) {
                (
                    edge.target.0 as usize,
                    edge.args.iter().map(|id| values[id.0 as usize]).collect(),
                )
            };
            let (target, args) = match &block.terminator {
                Terminator::Return(id) => {
                    return OsrOutcome::Completed {
                        result: Ok(to_value(values[id.0 as usize])),
                        steps: budget.steps - (steps - steps_of[block_index]),
                        loop_iterations: budget.loop_iterations - loops,
                    };
                }
                Terminator::Jump(edge) => next(edge),
                Terminator::Branch {
                    condition,
                    if_true,
                    if_false,
                } => {
                    if truthy(values[condition.0 as usize]) {
                        next(if_true)
                    } else {
                        next(if_false)
                    }
                }
            };
            let backward = matches!(block.terminator, Terminator::Jump(_))
                && ir.blocks[target].start_offset <= block.start_offset;
            if backward {
                if loops == 0 {
                    for (local, old) in undo.drain(..).rev() {
                        locals[local] = old;
                    }
                    return leave(&params, &locals, steps, loops);
                }
                loops -= 1;
            }
            steps -= steps_of[block_index];
            block_index = target;
            params = args;
        }
    }
}

fn exit_state(
    artifact: &OsrArtifact,
    entry: &OsrEntry,
    block_index: usize,
    params: &[V],
    locals: &[Option<V>],
    budget: RemainingBudget,
) -> DeoptState {
    let ir = &artifact.ir;
    let block = &ir.blocks[block_index];
    let mut env = RuntimeEnv::new(ir.value_count, ir.locals.len());
    for (id, v) in block.params.iter().zip(params) {
        env.set_value(*id, to_value(*v));
    }
    for (index, v) in locals.iter().enumerate() {
        env.set_local(LocalId(index as u32), v.map(to_value));
    }
    let frame = &entry.state.frames[0];
    let mut context = FrameContext::new(Arc::clone(&artifact.chunk));
    context.this = frame.this.clone();
    context.arguments = frame.arguments.clone();
    context.method_without_receiver = frame.method_without_receiver;
    let materialized = ir
        .materialize_frame(block.start_offset, &env, context)
        .expect("every block start is a safe point");
    let mut state = DeoptState::new(DeoptReason::Explicit("test backend left the loop"), budget);
    state.push_frame(materialized);
    state
}

// ---------------------------------------------------------------- helpers

fn policy(threshold: u64) -> TierPolicy {
    TierPolicy {
        promote_after_toplevel_loop_iterations: threshold,
        ..TierPolicy::default()
    }
}

fn engine(threshold: u64) -> JitEngine {
    JitEngine::with_backend(policy(threshold), Arc::new(Numeric))
}

fn compiled(source: &str) -> Chunk {
    compile(&parse(source).unwrap()).unwrap()
}

fn run(
    chunk: &Chunk,
    engine: Option<&JitEngine>,
    limits: ExecutionLimits,
) -> Result<Value, JsError> {
    let mut vm = Vm::new();
    vm.set_jit_engine(engine.cloned());
    vm.execute_with_limits(chunk, limits)
}

/// Runs `source` with no engine and with `engine`, asserts the results are
/// identical, and returns the shared result.
fn differential(
    source: &str,
    engine: &JitEngine,
    limits: ExecutionLimits,
) -> Result<Value, JsError> {
    let chunk = compiled(source);
    let baseline = run(&chunk, None, limits);
    let optimized = run(&chunk, Some(engine), limits);
    assert_eq!(baseline, optimized, "VM and OSR disagree on: {source}");
    baseline
}

fn limits(steps: u64, loops: u64) -> ExecutionLimits {
    ExecutionLimits {
        step_limit: steps,
        loop_iteration_limit: loops,
        ..ExecutionLimits::default()
    }
}

const SUM: &str = "{ let s = 0; let i = 0; while (i < 100) { s = s + i; i = i + 1; } s; }";

// ---------------------------------------------------- differential: results

#[test]
fn a_hot_top_level_loop_runs_to_completion_in_the_backend() {
    let engine = engine(10);
    let result = differential(SUM, &engine, ExecutionLimits::default());
    assert_eq!(result, Ok(Value::Number(4950.0)));
    let stats = engine.stats();
    assert_eq!(stats.osr_entries, 1);
    assert_eq!(stats.osr_completed, 1);
    assert_eq!(stats.osr_deopts, 0);
    let records = engine.loop_records();
    assert_eq!(records.len(), 1);
    assert_eq!((records[0].entries, records[0].deopts), (1, 0));
    assert_eq!(records[0].rejection, None);
}

#[test]
fn nested_loops_match_the_vm() {
    let source = "{ let t = 0; let i = 0; \
        while (i < 30) { let j = 0; while (j < 30) { t = t + i * j; j = j + 1; } i = i + 1; } t; }";
    let engine = engine(10);
    let result = differential(source, &engine, ExecutionLimits::default());
    assert_eq!(result, Ok(Value::Number(189225.0)));
    // The inner loop gets hot first and the backend finishes everything,
    // including the outer loop, so only one entry happens.
    assert_eq!(engine.stats().osr_entries, 1);
    assert_eq!(engine.stats().osr_completed, 1);
}

#[test]
fn branches_inside_loops_match_the_vm() {
    let source = "{ let evens = 0; let odds = 0; let i = 0; \
        while (i < 200) { if (i % 2 == 0) { evens = evens + i; } else { odds = odds + 1; } \
        i = i + 1; } evens * 1000 + odds; }";
    let engine = engine(25);
    differential(source, &engine, ExecutionLimits::default()).unwrap();
    assert_eq!(engine.stats().osr_completed, 1);
}

#[test]
fn a_non_number_leaves_optimized_code_and_the_vm_continues() {
    // The loop stores a boolean in `s` and then adds to it; the backend only
    // adds numbers, so it leaves at a safe point and the VM finishes the loop.
    let source = "{ let s = 0; let i = 0;         while (i < 40) { if (i == 30) { s = i == 30; } s = s + 1; i = i + 1; } s; }";
    let engine = engine(5);
    let result = differential(source, &engine, ExecutionLimits::default());
    assert_eq!(result, Ok(Value::Number(11.0)));
    assert_eq!(engine.stats().osr_deopts, 1);
    assert_eq!(engine.stats().osr_completed, 0);
    assert_eq!(engine.loop_records()[0].deopts, 1);
}

#[test]
fn closures_in_the_script_keep_the_loop_in_the_vm() {
    let source = "{ const f = (a) => a + 1; let s = 0; let i = 0; \
        while (i < 50) { s = f(s); i = i + 1; } s; }";
    let engine = engine(5);
    let result = differential(source, &engine, ExecutionLimits::default());
    assert_eq!(result, Ok(Value::Number(50.0)));
    assert_eq!(engine.stats().osr_entries, 0);
    assert!(matches!(
        engine.loop_records()[0].rejection,
        Some(OsrRejection::Lowering(_)) | Some(OsrRejection::SharedBinding { .. })
    ));
}

// --------------------------------------------------- differential: errors

#[test]
fn a_runtime_error_in_a_loop_is_raised_by_the_vm() {
    // `y` is read before its declaration runs: a temporal dead zone error.
    let source = "{ let i = 0; while (i < 50) { if (i == 40) { y; } i = i + 1; } let y = 1; }";
    let engine = engine(10);
    let result = differential(source, &engine, ExecutionLimits::default());
    assert!(result.is_err());
    assert_eq!(
        engine.stats().osr_deopts,
        1,
        "the VM raised it after a deopt"
    );
}

#[test]
fn exceptions_caught_around_a_loop_behave_the_same() {
    let source = "{ let i = 0; let r = 0; \
        try { while (i < 100) { if (i == 60) { throw 7; } i = i + 1; } } catch (e) { r = e + i; } r; }";
    let engine = engine(10);
    let result = differential(source, &engine, ExecutionLimits::default());
    assert_eq!(result, Ok(Value::Number(67.0)));
    // `try` is outside the lowering subset: a structured rejection, not an
    // entry with a handler.
    assert_eq!(engine.stats().osr_entries, 0);
    let rejection = engine.loop_records()[0].rejection.clone();
    assert!(matches!(rejection, Some(OsrRejection::Lowering(_))));
}

#[test]
fn an_uncaught_throw_in_a_loop_matches_the_vm() {
    let source = "{ let i = 0; while (i < 100) { if (i == 60) { throw 'boom'; } i = i + 1; } }";
    let engine = engine(10);
    assert!(differential(source, &engine, ExecutionLimits::default()).is_err());
}

// ----------------------------------------------- differential: limits

#[test]
fn step_limits_are_exhausted_at_the_same_point() {
    let engine = engine(10);
    let chunk = compiled(SUM);
    // The full run takes well under 2,000 steps; sweep across the limit.
    for steps in (1..2000).step_by(13) {
        let baseline = run(&chunk, None, limits(steps, u64::MAX));
        let optimized = run(&chunk, Some(&engine), limits(steps, u64::MAX));
        assert_eq!(baseline, optimized, "step limit {steps}");
    }
    assert!(engine.stats().osr_entries > 0, "the sweep entered the loop");
    assert!(engine.stats().osr_deopts > 0, "and ran out of budget in it");
}

#[test]
fn loop_iteration_limits_are_exhausted_at_the_same_point() {
    let engine = engine(10);
    let chunk = compiled(SUM);
    for loops in 0..=110 {
        let baseline = run(&chunk, None, limits(u64::MAX, loops));
        let optimized = run(&chunk, Some(&engine), limits(u64::MAX, loops));
        assert_eq!(baseline, optimized, "loop limit {loops}");
        if loops >= 100 {
            assert!(baseline.is_ok(), "loop limit {loops}");
        } else {
            assert_eq!(baseline.unwrap_err().category, JsErrorCategory::Limit);
        }
    }
}

#[test]
fn an_infinite_loop_is_still_bounded() {
    let engine = engine(10);
    let result = differential(
        "{ let i = 0; while (true) { i = i + 1; } }",
        &engine,
        limits(u64::MAX, 5000),
    );
    assert_eq!(result.unwrap_err().category, JsErrorCategory::Limit);
}

// ---------------------------------------------- differential: side effects

#[test]
fn realm_scripts_with_host_side_effects_are_unchanged() {
    let script = "var s = 0; var i = 0; while (i < 50) { s = s + note(i); i = i + 1; } s";
    let outcome = |with_engine: bool| {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&calls);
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
        let engine = engine(10);
        if with_engine {
            realm.set_jit_engine(Some(engine.clone()));
        }
        let result = realm.evaluate_script(script);
        (result, calls.load(Ordering::SeqCst), engine)
    };
    let (plain, plain_calls, _) = outcome(false);
    let (jit, jit_calls, engine) = outcome(true);
    assert_eq!(plain, Ok(Value::Number(1225.0)));
    assert_eq!(plain, jit);
    assert_eq!(
        (plain_calls, jit_calls),
        (50, 50),
        "no effect repeated or lost"
    );
    // Global bindings are outside the lowering subset.
    let records = engine.loop_records();
    assert_eq!(records.len(), 1);
    assert!(matches!(
        records[0].rejection,
        Some(OsrRejection::Lowering(_))
    ));
    assert_eq!(engine.stats().osr_rejections, 1);
}

// --------------------------------------------- thresholds and accounting

#[test]
fn the_threshold_is_exact_and_deterministic() {
    // 20 iterations take 20 backward jumps.
    let source = "{ let i = 0; while (i < 20) { i = i + 1; } i; }";
    for (threshold, entered) in [(19, true), (20, true), (21, false), (0, false)] {
        let engine = engine(threshold);
        let result = differential(source, &engine, ExecutionLimits::default());
        assert_eq!(result, Ok(Value::Number(20.0)));
        assert_eq!(
            engine.stats().osr_entries == 1,
            entered,
            "threshold {threshold}"
        );
    }
}

#[test]
fn disabled_policies_count_and_record_nothing() {
    for policy in [
        policy(0),
        TierPolicy {
            profiling: false,
            promote_after_toplevel_loop_iterations: 1,
            ..TierPolicy::default()
        },
    ] {
        let engine = JitEngine::with_backend(policy, Arc::new(Numeric));
        differential(SUM, &engine, ExecutionLimits::default()).unwrap();
        assert_eq!(engine.stats().osr_entries, 0);
        assert_eq!(engine.tracked_loops(), 0);
    }
}

#[test]
fn counted_loops_are_bounded_per_execution() {
    // Two sequential hot loops; only one may be tracked. With no backend the
    // first is rejected and the second is never counted.
    let source = "{ let i = 0; while (i < 30) { i = i + 1; } \
        let j = 0; while (j < 30) { j = j + 1; } i + j; }";
    let engine = JitEngine::new(TierPolicy {
        promote_after_toplevel_loop_iterations: 5,
        max_tracked_loops: 1,
        ..TierPolicy::default()
    });
    let chunk = compiled(source);
    assert_eq!(
        run(&chunk, Some(&engine), ExecutionLimits::default()),
        Ok(Value::Number(60.0))
    );
    assert_eq!(engine.tracked_loops(), 1);
    assert_eq!(
        engine.loop_records()[0].rejection,
        Some(OsrRejection::NoBackend)
    );
    // All 30 back edges of the second loop went uncounted.
    assert_eq!(engine.stats().osr_untracked_back_edges, 30);
}

// ---------------------------------------- identity, lifetime, invalidation

#[test]
fn loop_identity_is_stable_across_executions_and_distinct_across_scripts() {
    let engine = engine(10);
    let first = compiled(SUM);
    let second = compiled(SUM);
    assert_eq!(ScriptId::of(&first), ScriptId::of(&second));
    assert_ne!(
        ScriptId::of(&first),
        ScriptId::of(&compiled(&SUM.replace("100", "101")))
    );
    run(&first, Some(&engine), ExecutionLimits::default()).unwrap();
    run(&second, Some(&engine), ExecutionLimits::default()).unwrap();
    let records = engine.loop_records();
    assert_eq!(records.len(), 1, "one script, one loop, one record");
    assert_eq!(records[0].entries, 2);
    assert_eq!(
        records[0].key,
        LoopKey {
            script: ScriptId::of(&first),
            header: records[0].key.header
        }
    );
}

/// Declines every entry, remembering what it was given.
#[derive(Default)]
struct Probe {
    calls: AtomicUsize,
    chunk: Mutex<Option<Weak<Chunk>>>,
    validity: Mutex<Option<CodeValidity>>,
    entry: Mutex<Option<OsrEntry>>,
}

impl OptimizedBackend for Probe {
    fn run(&self, _: &CompiledArtifact, _: &CallRequest<'_>) -> BackendOutcome {
        BackendOutcome::Declined
    }
    fn enter_loop(&self, artifact: &OsrArtifact, entry: &OsrEntry) -> OsrOutcome {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.chunk.lock().unwrap() = Some(Arc::downgrade(&artifact.chunk));
        *self.validity.lock().unwrap() = Some(artifact.validity.clone());
        *self.entry.lock().unwrap() = Some(entry.clone());
        OsrOutcome::Declined
    }
}

#[test]
fn the_engine_retains_no_chunk_after_an_execution() {
    let probe = Arc::new(Probe::default());
    let engine = JitEngine::with_backend(policy(10), probe.clone());
    let chunk = compiled(SUM);
    assert_eq!(
        run(&chunk, Some(&engine), ExecutionLimits::default()),
        Ok(Value::Number(4950.0))
    );
    // The probe's copy of the entry holds the chunk too; release it.
    drop(probe.entry.lock().unwrap().take());
    let weak = probe.chunk.lock().unwrap().take().expect("entry attempted");
    assert!(weak.upgrade().is_none(), "the lowered chunk was dropped");
}

#[test]
fn a_declined_entry_is_recorded_once_and_not_retried() {
    let probe = Arc::new(Probe::default());
    let engine = JitEngine::with_backend(policy(10), probe.clone());
    let chunk = compiled(SUM);
    for _ in 0..3 {
        assert_eq!(
            run(&chunk, Some(&engine), ExecutionLimits::default()),
            Ok(Value::Number(4950.0))
        );
    }
    assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        engine.loop_records()[0].rejection,
        Some(OsrRejection::BackendDeclined)
    );
    assert_eq!(engine.stats().osr_rejections, 1);
}

#[test]
fn invalidation_forgets_rejections_and_retires_in_flight_artifacts() {
    let probe = Arc::new(Probe::default());
    let engine = JitEngine::with_backend(policy(10), probe.clone());
    let chunk = compiled(SUM);
    run(&chunk, Some(&engine), ExecutionLimits::default()).unwrap();
    let validity = probe.validity.lock().unwrap().take().unwrap();
    assert!(validity.is_valid());
    engine.invalidate_all();
    assert!(!validity.is_valid(), "artifact retired");
    assert_eq!(engine.tracked_loops(), 0, "rejection forgotten");
    run(&chunk, Some(&engine), ExecutionLimits::default()).unwrap();
    assert_eq!(probe.calls.load(Ordering::SeqCst), 2, "the loop is retried");
}

#[test]
fn the_entry_describes_the_vm_state_at_the_header() {
    let probe = Arc::new(Probe::default());
    let engine = JitEngine::with_backend(policy(10), probe.clone());
    let chunk = compiled(SUM);
    run(&chunk, Some(&engine), limits(100_000, 1_000)).unwrap();
    let entry = probe.entry.lock().unwrap().take().unwrap();
    let state = &entry.state;
    assert_eq!(state.frames.len(), 1);
    let frame = &state.frames[0];
    assert_eq!(frame.resume_offset, entry.key.header);
    assert_eq!(frame.stack_base, 0);
    assert!(frame.callee.is_none() && frame.arguments.is_empty());
    assert!(state.handlers.is_empty());
    // After 10 iterations: s = 0+1+...+9 and i = 10, in the innermost scope.
    let values: Vec<_> = frame.scopes[frame.scopes.len() - 1]
        .iter()
        .map(|slot| slot.value.clone())
        .collect();
    assert_eq!(
        values,
        vec![Some(Value::Number(45.0)), Some(Value::Number(10.0))]
    );
    // Ten backward jumps have been charged and no more.
    assert_eq!(state.budget.loop_iterations, 990);
    assert!(state.budget.steps < 100_000);
    assert_eq!(state.stack.len(), 1, "the completion value is on the stack");
    state.validate().unwrap();
}

// ------------------------------------------------------ structured rejections

#[test]
fn a_binding_shared_with_a_closure_is_rejected() {
    let source = "{ let c = 0; const f = () => c; let i = 0; \
        while (i < 50) { c = c + 1; i = i + 1; } f(); }";
    let engine = engine(10);
    let result = differential(source, &engine, ExecutionLimits::default());
    assert_eq!(result, Ok(Value::Number(50.0)));
    assert!(matches!(
        engine.loop_records()[0].rejection,
        Some(OsrRejection::SharedBinding { .. })
    ));
}

#[test]
fn a_loop_inside_an_iteration_is_rejected() {
    let source = "{ let s = 0; for (const x of [1, 2, 3, 4, 5, 6, 7, 8]) { s = s + x; } s; }";
    let engine = engine(3);
    let result = differential(source, &engine, ExecutionLimits::default());
    assert_eq!(result, Ok(Value::Number(36.0)));
    assert_eq!(
        engine.loop_records()[0].rejection,
        Some(OsrRejection::ActiveIterator)
    );
}

#[test]
fn an_engine_without_a_backend_records_that_reason() {
    let engine = JitEngine::new(policy(10));
    let result = differential(SUM, &engine, ExecutionLimits::default());
    assert_eq!(result, Ok(Value::Number(4950.0)));
    assert_eq!(
        engine.loop_records()[0].rejection,
        Some(OsrRejection::NoBackend)
    );
}

// ------------------------------------------------- the exit is validated

type Answer = Box<dyn FnOnce(&OsrEntry) -> OsrOutcome + Send>;

struct Scripted(Mutex<Option<Answer>>);

impl Scripted {
    fn engine(
        threshold: u64,
        answer: impl FnOnce(&OsrEntry) -> OsrOutcome + Send + 'static,
    ) -> JitEngine {
        JitEngine::with_backend(
            policy(threshold),
            Arc::new(Self(Mutex::new(Some(Box::new(answer))))),
        )
    }
}

impl OptimizedBackend for Scripted {
    fn run(&self, _: &CompiledArtifact, _: &CallRequest<'_>) -> BackendOutcome {
        BackendOutcome::Declined
    }
    fn enter_loop(&self, _: &OsrArtifact, entry: &OsrEntry) -> OsrOutcome {
        match self.0.lock().unwrap().take() {
            Some(answer) => answer(entry),
            None => OsrOutcome::Declined,
        }
    }
}

#[test]
fn an_exit_with_more_budget_than_the_entry_is_refused() {
    let engine = Scripted::engine(10, |entry| {
        let mut state = entry.state.clone();
        state.budget.steps += 1;
        OsrOutcome::Deopt(state)
    });
    let error = run(&compiled(SUM), Some(&engine), ExecutionLimits::default()).unwrap_err();
    assert!(error.message.contains("invalid OSR exit"), "{error:?}");
}

#[test]
fn an_exit_for_a_different_script_is_refused() {
    let other = Arc::new(compiled("1;"));
    let engine = Scripted::engine(10, move |entry| {
        let mut state = entry.state.clone();
        state.frames[0].chunk = Arc::clone(&other);
        state.frames[0].resume_offset = 0;
        OsrOutcome::Deopt(state)
    });
    let error = run(&compiled(SUM), Some(&engine), ExecutionLimits::default()).unwrap_err();
    assert!(error.message.contains("invalid OSR exit"), "{error:?}");
}

#[test]
fn an_unchanged_exit_continues_in_the_vm_exactly_once() {
    let engine = Scripted::engine(10, |entry| OsrOutcome::Deopt(entry.state.clone()));
    let result = run(&compiled(SUM), Some(&engine), ExecutionLimits::default());
    assert_eq!(result, Ok(Value::Number(4950.0)));
    assert_eq!(engine.stats().osr_deopts, 1);
}

#[test]
fn a_backend_cannot_overdraw_the_budget() {
    let engine = Scripted::engine(10, |_| OsrOutcome::Completed {
        result: Ok(Value::Undefined),
        steps: 10_000_000,
        loop_iterations: 0,
    });
    let error = run(&compiled(SUM), Some(&engine), limits(5_000, 1_000)).unwrap_err();
    assert_eq!(error.category, JsErrorCategory::Limit);
}

#[test]
fn a_completed_error_is_not_delivered_twice() {
    let engine = Scripted::engine(10, |_| OsrOutcome::Completed {
        result: Err(JsError::new("from optimized code")),
        steps: 1,
        loop_iterations: 0,
    });
    let error = run(&compiled(SUM), Some(&engine), ExecutionLimits::default()).unwrap_err();
    assert_eq!(error.message, "from optimized code");
}

// ------------------------------------------------------------- benchmark

/// Transition overhead and steady-state benefit of OSR.
///
/// Ignored because timings are machine dependent and meaningless in a debug
/// build. Run it with:
///
/// ```text
/// cargo test --release -p js --test jit_osr -- --ignored --nocapture osr_benchmark
/// ```
///
/// It reports (1) the cost of one transition, measured on a loop that is
/// just long enough to cross the threshold, and (2) the per-iteration cost of
/// a long loop in the VM and after OSR. The backend is a small IR evaluator
/// over numbers, not native code, so the second figure shows what leaving the
/// VM's dispatch loop is worth for a numeric loop, not a promise about a
/// future native backend.
#[test]
#[ignore = "timing benchmark; run with --release --ignored --nocapture"]
fn osr_benchmark() {
    use std::time::Instant;
    let long = |n: u64| {
        format!("{{ let s = 0; let i = 0; while (i < {n}) {{ s = s + i * 2; i = i + 1; }} s; }}")
    };
    let unlimited = limits(u64::MAX, u64::MAX);

    // Steady state.
    let n = 2_000_000;
    let chunk = compiled(&long(n));
    let started = Instant::now();
    let baseline = run(&chunk, None, unlimited).unwrap();
    let vm_time = started.elapsed();
    let hot = engine(1000);
    let started = Instant::now();
    let optimized = run(&chunk, Some(&hot), unlimited).unwrap();
    let osr_time = started.elapsed();
    assert_eq!(baseline, optimized);
    assert_eq!(hot.stats().osr_completed, 1);
    println!(
        "steady state, {n} iterations: VM {vm_time:?} ({:.1} ns/iter), OSR {osr_time:?} ({:.1} ns/iter), speedup {:.2}x",
        vm_time.as_nanos() as f64 / n as f64,
        osr_time.as_nanos() as f64 / n as f64,
        vm_time.as_secs_f64() / osr_time.as_secs_f64()
    );

    // Transition overhead: a loop that crosses a threshold of 10 and then
    // finishes almost immediately, run many times.
    let runs: u64 = 2_000;
    let short = compiled(&long(12));
    let started = Instant::now();
    for _ in 0..runs {
        run(&short, None, unlimited).unwrap();
    }
    let plain = started.elapsed();
    let engine = engine(10);
    let started = Instant::now();
    for _ in 0..runs {
        run(&short, Some(&engine), unlimited).unwrap();
    }
    let entered = started.elapsed();
    assert_eq!(engine.stats().osr_completed, runs);
    println!(
        "transition, {runs} runs of a 12-iteration loop: VM {:.2} us/run, OSR {:.2} us/run, overhead {:.2} us per transition",
        plain.as_secs_f64() * 1e6 / runs as f64,
        entered.as_secs_f64() * 1e6 / runs as f64,
        (entered.as_secs_f64() - plain.as_secs_f64()) * 1e6 / runs as f64
    );
}
