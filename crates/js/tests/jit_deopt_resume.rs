//! Tests for resuming the VM from a backend's mid-call deoptimization
//! (`BackendOutcome::Deoptimized`).
//!
//! No production native backend is wired in here, so `Scripted` plays one. It
//! executes the lowered IR of straight-line functions over numbers, checks a
//! real type guard before every binary operation, and, when that guard fails
//! or it reaches a call it cannot make, builds a [`DeoptExit`] with the
//! documented materialization API. Every result is compared with a baseline
//! VM run of the same program.

use js::ast::BinaryOperator;
use js::bytecode::{Chunk, FunctionTemplate, Instruction, compile};
use js::jit::{
    BackendOutcome, CallRequest, CompiledArtifact, Constant, DeoptExit, DeoptReason, DeoptState,
    FrameContext, FrameState, Guard, GuardPoint, HandlerState, IrFunction, IrOp, JitEngine,
    OptimizedBackend, RemainingBudget, ReturnKind, RuntimeEnv, SafePoint, Terminator, TierPolicy,
    ValueKind, check_guards, lower_function,
};
use js::runtime::ExecutionLimits;
use js::{JsError, JsErrorCategory, Value, Vm, parse};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

type Tamper = fn(&mut DeoptExit);

/// How `Scripted` leaves optimized code at a call.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AtCall {
    /// Deoptimize at the call instruction; the VM makes the call.
    Exit,
    /// The backend already entered the callee: deoptimize with the caller
    /// suspended after the call and the callee at its first instruction.
    EnterCallee,
}

struct Scripted {
    at_call: AtCall,
    templates: Vec<Arc<FunctionTemplate>>,
    tamper: Option<Tamper>,
    completed: AtomicUsize,
    deoptimized: AtomicUsize,
}

impl Scripted {
    fn new(source_chunk: &Chunk, at_call: AtCall, tamper: Option<Tamper>) -> Arc<Self> {
        Arc::new(Self {
            at_call,
            templates: source_chunk.functions.clone(),
            tamper,
            completed: AtomicUsize::new(0),
            deoptimized: AtomicUsize::new(0),
        })
    }

    fn exit(
        &self,
        artifact: &CompiledArtifact,
        request: &CallRequest<'_>,
        env: &RuntimeEnv,
        offset: usize,
        reason: DeoptReason,
        call: Option<(&Value, &[Value])>,
    ) -> BackendOutcome {
        let ir = &artifact.ir;
        // One step per bytecode instruction already executed, in program
        // order: the safe point precedes the instruction at `offset`.
        let executed = ir
            .deopt_sites
            .iter()
            .position(|site| site.bytecode_offset == offset)
            .expect("site") as u64;
        // A backend that cannot afford the work it already did declines
        // before any effect, and the VM runs the call itself.
        if executed + 1 > request.steps_available {
            return BackendOutcome::Declined;
        }
        let mut context = FrameContext::new(Arc::clone(&artifact.chunk));
        context.arguments = request.arguments.to_vec();
        let mut budget = RemainingBudget {
            steps: request.steps_available - executed,
            loop_iterations: request.loop_iterations_available,
            call_depth_limit: request.call_depth_limit,
        };
        let mut state = DeoptState::new(reason, budget);
        let callee = call.and_then(|(callee, args)| match (self.at_call, callee) {
            (AtCall::EnterCallee, Value::Function(function)) => self
                .templates
                .iter()
                .find(|template| template.name == function.name())
                .map(|template| (function.clone(), Arc::clone(template), args.to_vec())),
            _ => None,
        });
        match callee {
            Some((function, template, args)) => {
                let callee_ir = lower_function(&template).expect("callee lowers");
                state.push_frame(ir.materialize_caller_frame(offset, env, context).unwrap());
                let mut inner = FrameContext::new(Arc::clone(&template.chunk));
                inner.arguments = args;
                inner.callee = Some(function);
                let empty = RuntimeEnv::new(callee_ir.value_count, callee_ir.locals.len());
                state.push_frame(callee_ir.materialize_frame(0, &empty, inner).unwrap());
                // The backend also executed the call instruction itself.
                budget.steps -= 1;
                state.budget = budget;
            }
            None => state.push_frame(ir.materialize_frame(offset, env, context).unwrap()),
        }
        let mut exit = DeoptExit {
            safe_point: SafePoint {
                key: artifact.key,
                bytecode_offset: offset,
            },
            state,
        };
        if let Some(tamper) = self.tamper {
            tamper(&mut exit);
        }
        self.deoptimized.fetch_add(1, Ordering::SeqCst);
        BackendOutcome::Deoptimized(Box::new(exit))
    }
}

impl OptimizedBackend for Scripted {
    fn run(&self, artifact: &CompiledArtifact, request: &CallRequest<'_>) -> BackendOutcome {
        let ir = &artifact.ir;
        if !artifact.validity.is_valid() || ir.blocks.len() != 1 {
            return BackendOutcome::Declined;
        }
        let mut env = RuntimeEnv::new(ir.value_count, ir.locals.len());
        for inst in &ir.blocks[0].insts {
            let offset = inst.bytecode_offset;
            let value = |env: &RuntimeEnv, id| env.value(id).cloned().expect("value defined");
            let produced = match &inst.op {
                IrOp::Constant(Constant::Number(n)) => Some(Value::Number(*n)),
                IrOp::Constant(Constant::Undefined) => Some(Value::Undefined),
                IrOp::Argument(index) => Some(
                    request
                        .arguments
                        .get(usize::from(*index))
                        .cloned()
                        .unwrap_or(Value::Undefined),
                ),
                IrOp::DeclareLocal(local) => {
                    env.set_local(*local, None);
                    None
                }
                IrOp::InitLocal { local, value: id } | IrOp::StoreLocal { local, value: id } => {
                    let stored = value(&env, *id);
                    env.set_local(*local, Some(stored));
                    None
                }
                IrOp::LoadLocal(local) => match env.local(*local) {
                    Some(stored) => Some(stored.clone()),
                    None => return BackendOutcome::Declined,
                },
                IrOp::Binary { op, lhs, rhs } => {
                    let points = [*lhs, *rhs].map(|operand| GuardPoint {
                        guard: Guard::ValueType {
                            value: operand,
                            expected: ValueKind::Number,
                        },
                        deopt_offset: offset,
                    });
                    if let Err(failure) = check_guards(&points, &env) {
                        let reason = DeoptReason::GuardFailed(failure);
                        return self.exit(artifact, request, &env, offset, reason, None);
                    }
                    let (Value::Number(l), Value::Number(r)) =
                        (value(&env, *lhs), value(&env, *rhs))
                    else {
                        unreachable!("guards passed")
                    };
                    Some(Value::Number(match op {
                        BinaryOperator::Add => l + r,
                        BinaryOperator::Subtract => l - r,
                        BinaryOperator::Multiply => l * r,
                        _ => {
                            let reason = DeoptReason::Explicit("operator not optimized");
                            return self.exit(artifact, request, &env, offset, reason, None);
                        }
                    }))
                }
                IrOp::Call { callee, args } => {
                    let callee = value(&env, *callee);
                    let args: Vec<Value> = args.iter().map(|id| value(&env, *id)).collect();
                    let reason = DeoptReason::Explicit("call");
                    return self.exit(
                        artifact,
                        request,
                        &env,
                        offset,
                        reason,
                        Some((&callee, &args)),
                    );
                }
                _ => return BackendOutcome::Declined,
            };
            if let (Some(result), Some(produced)) = (inst.result, produced) {
                env.set_value(result, produced);
            }
        }
        let Terminator::Return(id) = ir.blocks[0].terminator else {
            return BackendOutcome::Declined;
        };
        let steps = ir.deopt_sites.len() as u64;
        if steps > request.steps_available {
            return BackendOutcome::Declined;
        }
        self.completed.fetch_add(1, Ordering::SeqCst);
        BackendOutcome::Completed {
            result: Ok(env.value(id).cloned().expect("returned value")),
            steps,
            loop_iterations: 0,
        }
    }
}

fn chunk_of(source: &str) -> Chunk {
    compile(&parse(source).unwrap()).unwrap()
}

fn limits(steps: u64, loops: u64, depth: u64) -> ExecutionLimits {
    ExecutionLimits {
        step_limit: steps,
        loop_iteration_limit: loops,
        call_depth_limit: depth,
    }
}

fn baseline(chunk: &Chunk, limits: ExecutionLimits) -> Result<Value, JsError> {
    Vm::new().execute_with_limits(chunk, limits)
}

fn optimized(
    chunk: &Chunk,
    backend: &Arc<Scripted>,
    limits: ExecutionLimits,
) -> (Result<Value, JsError>, JitEngine) {
    let engine = JitEngine::with_backend(
        TierPolicy {
            promote_after_calls: 1,
            ..TierPolicy::default()
        },
        Arc::clone(backend) as Arc<dyn OptimizedBackend>,
    );
    let mut vm = Vm::new();
    vm.set_jit_engine(Some(engine.clone()));
    (vm.execute_with_limits(chunk, limits), engine)
}

/// Asserts that the optimized run matches the baseline for the default
/// limits and returns the result.
fn same_as_baseline(source: &str, at_call: AtCall) -> (Result<Value, JsError>, Arc<Scripted>) {
    let chunk = chunk_of(source);
    let backend = Scripted::new(&chunk, at_call, None);
    let expected = baseline(&chunk, ExecutionLimits::default());
    let (actual, _) = optimized(&chunk, &backend, ExecutionLimits::default());
    assert_eq!(actual, expected, "{source}");
    (actual, backend)
}

/// Compares the optimized run with the baseline under every step limit from
/// 1 up to a few past the point where the baseline first succeeds.
fn sweep_step_limits(source: &str, at_call: AtCall) {
    let chunk = chunk_of(source);
    let backend = Scripted::new(&chunk, at_call, None);
    let mut first_success = None;
    for steps in 1..2000 {
        let expected = baseline(&chunk, limits(steps, 100_000, 64));
        let (actual, _) = optimized(&chunk, &backend, limits(steps, 100_000, 64));
        assert_eq!(actual, expected, "step limit {steps}: {source}");
        if expected.is_ok() && first_success.is_none() {
            first_success = Some(steps);
        }
        if first_success.is_some_and(|first| steps > first + 3) {
            break;
        }
    }
    assert!(first_success.is_some(), "the program fits the sweep");
    assert!(
        backend.deoptimized.load(Ordering::SeqCst) > 0,
        "the sweep exercised deoptimization"
    );
}

// --------------------------------------------------------- guard failures

const GUARD_PROGRAM: &str = "function f(a, b) { let t = a * 2; return t + b; } \
    let s = 0; let i = 0; while (i < 5) { s = s + f(i, 1); i = i + 1; } \
    f(s, \"x\")";

#[test]
fn a_failed_type_guard_resumes_mid_call_with_the_baseline_result() {
    let (result, backend) = same_as_baseline(GUARD_PROGRAM, AtCall::Exit);
    assert_eq!(result, Ok(Value::String("50x".into())));
    assert_eq!(backend.completed.load(Ordering::SeqCst), 5);
    assert_eq!(backend.deoptimized.load(Ordering::SeqCst), 1);
}

#[test]
fn engine_statistics_count_deoptimized_calls() {
    let chunk = chunk_of(GUARD_PROGRAM);
    let backend = Scripted::new(&chunk, AtCall::Exit, None);
    let (_, engine) = optimized(&chunk, &backend, ExecutionLimits::default());
    let stats = engine.stats();
    assert_eq!(stats.optimized_calls, 5);
    assert_eq!(stats.deoptimized_calls, 1);
    assert_eq!(stats.rejected_exits, 0);
}

#[test]
fn operands_below_the_call_survive_the_deoptimization() {
    // `10 + f(...)`: the pending 10 lives on the caller's operand stack, and
    // `1 + ...` inside the callee puts an operand under the guarded add.
    let source = "function f(a) { return 1 + (a + 2); } 10 + f(\"q\")";
    let (result, backend) = same_as_baseline(source, AtCall::Exit);
    assert_eq!(result, Ok(Value::String("101q2".into())));
    assert_eq!(backend.deoptimized.load(Ordering::SeqCst), 1);
}

// ----------------------------------------------------------------- budgets

#[test]
fn step_budgets_are_exact_across_deoptimization() {
    // Every limit gives the baseline's result: the same successes and the same
    // limit errors, so no step was charged twice or forgotten.
    sweep_step_limits(GUARD_PROGRAM, AtCall::Exit);
}

#[test]
fn loop_budgets_are_exact_across_deoptimization() {
    let chunk = chunk_of(GUARD_PROGRAM);
    let backend = Scripted::new(&chunk, AtCall::Exit, None);
    for loops in 0..9 {
        let expected = baseline(&chunk, limits(100_000, loops, 64));
        let (actual, _) = optimized(&chunk, &backend, limits(100_000, loops, 64));
        assert_eq!(actual, expected, "loop limit {loops}");
    }
}

// ------------------------------------------------------------ nested calls

const NESTED: &str = "function g(x) { return x + 10; } \
    function f(h, a) { let t = a + 1; return h(t) + 2; } \
    let r = 1 + f(g, 4); \
    r + f(g, \"q\")";

#[test]
fn a_callee_the_backend_already_entered_continues_under_its_caller() {
    let (result, backend) = same_as_baseline(NESTED, AtCall::EnterCallee);
    assert!(result.is_ok());
    assert!(backend.deoptimized.load(Ordering::SeqCst) >= 2);
}

#[test]
fn nested_deoptimization_inside_vm_frames_matches_the_baseline() {
    // `f` leaves optimized code at its call; the VM then calls `g`, which is
    // optimized and deoptimizes again on top of the VM's own frames.
    let (result, backend) = same_as_baseline(NESTED, AtCall::Exit);
    assert!(result.is_ok());
    assert!(backend.deoptimized.load(Ordering::SeqCst) >= 3);
}

#[test]
fn nested_step_budgets_are_exact() {
    sweep_step_limits(NESTED, AtCall::EnterCallee);
    sweep_step_limits(NESTED, AtCall::Exit);
}

#[test]
fn call_depth_limits_match_the_baseline() {
    let chunk = chunk_of(NESTED);
    for mode in [AtCall::Exit, AtCall::EnterCallee] {
        let backend = Scripted::new(&chunk, mode, None);
        for depth in 1..6 {
            let expected = baseline(&chunk, limits(100_000, 100_000, depth));
            let (actual, _) = optimized(&chunk, &backend, limits(100_000, 100_000, depth));
            assert_eq!(actual, expected, "call depth limit {depth}");
        }
    }
}

// ------------------------------------------------------ exception handlers

const CATCH_PROGRAM: &str = "function f(a) { let t = a + 1; return t(); } \
    function run() { try { return f(1); } catch (e) { return \"caught\"; } } \
    run()";

#[test]
fn errors_after_resume_reach_the_callers_handlers() {
    let (result, _) = same_as_baseline(CATCH_PROGRAM, AtCall::Exit);
    assert_eq!(result, Ok(Value::String("caught".into())));
    let uncaught = "function f(a) { let t = a + 1; return t(); } f(1)";
    let (result, backend) = same_as_baseline(uncaught, AtCall::Exit);
    assert_eq!(result.unwrap_err().category, JsErrorCategory::Runtime);
    assert_eq!(backend.deoptimized.load(Ordering::SeqCst), 1);
}

#[test]
fn thrown_values_cross_the_resumed_frames_unchanged() {
    let source = "function thrower(x) { throw x; } \
        function f(g, a) { let t = a + 1; return g(t); } \
        let r = 0; try { r = f(thrower, 41); } catch (e) { r = e; } r";
    let (result, _) = same_as_baseline(source, AtCall::Exit);
    assert_eq!(result, Ok(Value::Number(42.0)));
}

#[test]
fn limit_errors_are_not_caught_after_resume() {
    sweep_step_limits(CATCH_PROGRAM, AtCall::Exit);
    let chunk = chunk_of(CATCH_PROGRAM);
    let backend = Scripted::new(&chunk, AtCall::Exit, None);
    // Too few steps to finish: still a limit error, never "caught".
    let (result, _) = optimized(&chunk, &backend, limits(12, 100, 64));
    assert_eq!(result.unwrap_err().category, JsErrorCategory::Limit);
}

/// A backend that returns a hand-built exit, to check state the lowering
/// cannot produce (exception handlers inside the optimized call).
type Script = dyn Fn(&CompiledArtifact, &CallRequest<'_>) -> BackendOutcome + Send + Sync;

struct Fixed(Box<Script>);

impl OptimizedBackend for Fixed {
    fn run(&self, artifact: &CompiledArtifact, request: &CallRequest<'_>) -> BackendOutcome {
        (self.0)(artifact, request)
    }
}

fn call_offset(ir: &IrFunction) -> usize {
    ir.blocks
        .iter()
        .flat_map(|block| &block.insts)
        .find(|inst| matches!(inst.op, IrOp::Call { .. }))
        .expect("call")
        .bytecode_offset
}

const HANDLER_PROGRAM: &str = "function h() { try { throw 5; } catch (e) { return e + 1; } } \
    function f(g) { return g() + 100; } f(h)";

/// An exit where `f` is suspended in `g()` and `h` stopped at its `throw`
/// inside a `try`, with `with_handler` choosing whether the handler record
/// is included.
fn handler_backend(with_handler: bool) -> Arc<Fixed> {
    let chunk = chunk_of(HANDLER_PROGRAM);
    let h = chunk.functions[0].clone();
    let throw_offset = h
        .chunk
        .code
        .iter()
        .position(|instruction| *instruction == Instruction::Throw)
        .unwrap();
    let Some(Instruction::EnterTry(target)) = h
        .chunk
        .code
        .iter()
        .find(|instruction| matches!(instruction, Instruction::EnterTry(_)))
        .copied()
    else {
        panic!("h has a try");
    };
    Arc::new(Fixed(Box::new(move |artifact, request| {
        let ir = &artifact.ir;
        let call = call_offset(ir);
        let site = ir.deopt_site(call).unwrap();
        let mut env = RuntimeEnv::new(ir.value_count, ir.locals.len());
        env.set_value(site.stack[0], request.arguments[0].clone());
        for (index, local) in ir.locals.iter().enumerate() {
            if local.name == "g" {
                env.set_local(
                    js::jit::LocalId(index as u32),
                    Some(request.arguments[0].clone()),
                );
            }
        }
        let mut context = FrameContext::new(Arc::clone(&artifact.chunk));
        context.arguments = request.arguments.to_vec();
        let executed = ir
            .deopt_sites
            .iter()
            .position(|s| s.bytecode_offset == call)
            .unwrap() as u64
            + 1;
        let budget = RemainingBudget {
            steps: request.steps_available - executed - throw_offset as u64,
            loop_iterations: request.loop_iterations_available,
            call_depth_limit: request.call_depth_limit,
        };
        let mut state = DeoptState::new(DeoptReason::Explicit("handler"), budget);
        state.push_frame(ir.materialize_caller_frame(call, &env, context).unwrap());
        state.push_frame(inner_frame(&h, throw_offset));
        if with_handler {
            state.handlers.push(HandlerState {
                target,
                frame_depth: 1,
                stack_height: 0,
                scope_depth: 1,
            });
        }
        BackendOutcome::Deoptimized(Box::new(DeoptExit {
            safe_point: SafePoint {
                key: artifact.key,
                bytecode_offset: call,
            },
            state,
        }))
    })))
}

/// `h` stopped before its `throw`, inside the try, with the thrown value on
/// its operand stack and the two empty scopes the compiler opened.
fn inner_frame(h: &FunctionTemplate, throw_offset: usize) -> js::jit::MaterializedFrame {
    js::jit::MaterializedFrame {
        frame: FrameState {
            chunk: Arc::clone(&h.chunk),
            resume_offset: throw_offset,
            scopes: vec![Vec::new(), Vec::new()],
            stack_base: 0,
            this: Some(Value::Undefined),
            arguments: Vec::new(),
            callee: None,
            new_target: None,
            method_without_receiver: false,
            mode: ReturnKind::Call,
        },
        operand_stack: vec![Value::Number(5.0)],
    }
}

fn run_fixed(backend: Arc<Fixed>) -> (Result<Value, JsError>, JitEngine) {
    let chunk = chunk_of(HANDLER_PROGRAM);
    let engine = JitEngine::with_backend(
        TierPolicy {
            promote_after_calls: 1,
            ..TierPolicy::default()
        },
        backend,
    );
    let mut vm = Vm::new();
    vm.set_jit_engine(Some(engine.clone()));
    (vm.execute(&chunk), engine)
}

#[test]
fn handlers_inside_the_optimized_call_are_rebased_and_keep_working() {
    let expected = baseline(&chunk_of(HANDLER_PROGRAM), ExecutionLimits::default());
    assert_eq!(expected, Ok(Value::Number(106.0)));
    let (actual, engine) = run_fixed(handler_backend(true));
    assert_eq!(actual, expected);
    assert_eq!(engine.stats().deoptimized_calls, 1);

    // Without the record the throw has nowhere to go: the handler record is
    // what carries the protection across.
    let (actual, _) = run_fixed(handler_backend(false));
    assert_eq!(actual.unwrap_err().category, JsErrorCategory::Thrown);
}

// ------------------------------------------------- invalid or incomplete state

const FAIL_CLOSED: &str = "function f(a, b) { let t = a * 2; return t + b; } \
    function run() { try { return f(2, \"x\"); } catch (e) { return \"caught\"; } } \
    run()";

fn assert_fails_closed(tamper: Tamper, at_call: AtCall) {
    let chunk = chunk_of(FAIL_CLOSED);
    assert_eq!(
        baseline(&chunk, ExecutionLimits::default()),
        Ok(Value::String("4x".into()))
    );
    let backend = Scripted::new(&chunk, at_call, Some(tamper));
    let (result, engine) = optimized(&chunk, &backend, ExecutionLimits::default());
    let error = result.expect_err("a bad exit must not run");
    assert_eq!(
        error.category,
        JsErrorCategory::Jit,
        "scripts cannot catch it: {error:?}"
    );
    assert!(error.message.contains("invalid deoptimization exit"));
    assert_eq!(engine.stats().rejected_exits, 1);
    assert_eq!(engine.stats().deoptimized_calls, 0);
}

#[test]
fn exits_for_the_wrong_safe_point_fail_closed() {
    assert_fails_closed(|exit| exit.safe_point.bytecode_offset += 1, AtCall::Exit);
    assert_fails_closed(
        |exit| exit.safe_point.bytecode_offset = usize::MAX,
        AtCall::Exit,
    );
}

#[test]
fn exits_for_another_artifact_fail_closed() {
    let other = chunk_of("function g(a) { return a + 1; } g(1) + g(2)");
    let engine = JitEngine::with_backend(
        TierPolicy {
            promote_after_calls: 1,
            ..TierPolicy::default()
        },
        Scripted::new(&other, AtCall::Exit, None),
    );
    let mut vm = Vm::new();
    vm.set_jit_engine(Some(engine.clone()));
    vm.execute(&other).unwrap();
    let foreign = engine.artifact(&other.functions[0].chunk).unwrap().key;
    // Only the key of a different artifact is wrong; everything else is a
    // well-formed exit.
    static FOREIGN: std::sync::OnceLock<js::jit::CodeKey> = std::sync::OnceLock::new();
    FOREIGN.set(foreign).ok();
    assert_fails_closed(
        |exit| exit.safe_point.key = *FOREIGN.get().unwrap(),
        AtCall::Exit,
    );
}

#[test]
fn incomplete_or_inconsistent_states_fail_closed() {
    // No frames.
    assert_fails_closed(|exit| exit.state.frames.clear(), AtCall::Exit);
    // A missing operand: the guarded add would pop the caller's values.
    assert_fails_closed(
        |exit| {
            exit.state.stack.pop();
        },
        AtCall::Exit,
    );
    // An extra operand.
    assert_fails_closed(
        |exit| exit.state.stack.push(Value::Number(1.0)),
        AtCall::Exit,
    );
    // Resume offset outside the chunk.
    assert_fails_closed(
        |exit| exit.state.frames[0].resume_offset = usize::MAX,
        AtCall::Exit,
    );
    // Not the artifact's function.
    assert_fails_closed(
        |exit| exit.state.frames[0].chunk = Arc::new(Chunk::new()),
        AtCall::Exit,
    );
    // Wrong return mode.
    assert_fails_closed(
        |exit| exit.state.frames[0].mode = ReturnKind::Construct,
        AtCall::Exit,
    );
    // A scope that does not match the safe point's shape.
    assert_fails_closed(
        |exit| exit.state.frames[0].scopes.push(Vec::new()),
        AtCall::Exit,
    );
    // A handler that names a frame that does not exist.
    assert_fails_closed(
        |exit| {
            exit.state.handlers.push(HandlerState {
                target: 0,
                frame_depth: 7,
                stack_height: 0,
                scope_depth: 0,
            });
        },
        AtCall::Exit,
    );
    // A nested exit whose caller frame resumes at the wrong place.
    assert_fails_closed(
        |exit| {
            if exit.state.frames.len() > 1 {
                exit.state.frames[0].resume_offset -= 1;
            } else {
                exit.state.frames[0].resume_offset += 1;
            }
        },
        AtCall::Exit,
    );
}

#[test]
fn budgets_that_overdraw_or_disagree_fail_closed() {
    assert_fails_closed(|exit| exit.state.budget.steps = u64::MAX, AtCall::Exit);
    assert_fails_closed(
        |exit| exit.state.budget.loop_iterations = u64::MAX,
        AtCall::Exit,
    );
    assert_fails_closed(|exit| exit.state.budget.call_depth_limit += 1, AtCall::Exit);
}

#[test]
fn a_rejected_exit_leaves_the_vm_reusable() {
    let chunk = chunk_of(FAIL_CLOSED);
    let backend = Scripted::new(&chunk, AtCall::Exit, Some(|exit| exit.state.frames.clear()));
    let engine = JitEngine::with_backend(
        TierPolicy {
            promote_after_calls: 1,
            ..TierPolicy::default()
        },
        backend,
    );
    let mut vm = Vm::new();
    vm.set_jit_engine(Some(engine));
    assert_eq!(
        vm.execute(&chunk).unwrap_err().category,
        JsErrorCategory::Jit
    );
    // The same VM runs a program that never reaches the backend.
    assert_eq!(vm.execute(&chunk_of("1 + 2")), Ok(Value::Number(3.0)));
}

#[test]
fn resuming_requires_a_state_the_vm_can_validate() {
    // The existing whole-computation entry point keeps rejecting bad state.
    let state = DeoptState::new(
        DeoptReason::Explicit("empty"),
        RemainingBudget {
            steps: 10,
            loop_iterations: 10,
            call_depth_limit: 10,
        },
    );
    assert_eq!(
        Vm::new().resume(state).unwrap_err().category,
        JsErrorCategory::Runtime
    );
}
