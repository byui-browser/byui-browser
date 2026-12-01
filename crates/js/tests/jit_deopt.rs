//! Tests for guards, deoptimization records, and VM fallback (issue #493).
//!
//! No native backend exists yet, so each test plays the backend's part: it
//! lowers a function, fills a `RuntimeEnv` with the concrete values optimized
//! code would hold, checks guards, and on failure materializes a `DeoptState`
//! and resumes the VM. Every result is compared with a pure VM run.

use js::ast::{BinaryOperator, VarKind};
use js::bytecode::{Chunk, Instruction, compile};
use js::jit::{
    CodeValidity, DeoptError, DeoptReason, DeoptState, FrameContext, FrameState, Guard,
    GuardFailureReason, GuardPoint, HandlerState, IrFunction, IrOp, PropertyAssumption,
    RemainingBudget, ReturnKind, RuntimeEnv, ValueKind, check_guards, lower_function,
};
use js::runtime::ExecutionLimits;
use js::{Function, JsError, JsErrorCategory, Object, Value, Vm, parse};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

fn budget() -> RemainingBudget {
    let limits = ExecutionLimits::default();
    RemainingBudget {
        steps: limits.step_limit,
        loop_iterations: limits.loop_iteration_limit,
        call_depth_limit: limits.call_depth_limit,
    }
}

fn explicit() -> DeoptReason {
    DeoptReason::Explicit("test")
}

/// Runs `source` purely in the VM.
fn run(source: &str) -> Result<Value, JsError> {
    Vm::new().execute(&compile(&parse(source).unwrap()).unwrap())
}

fn call_offset(ir: &IrFunction) -> usize {
    op_offset(ir, |op| matches!(op, IrOp::Call { .. }))
}

fn add_offset(ir: &IrFunction) -> usize {
    op_offset(ir, |op| {
        matches!(
            op,
            IrOp::Binary {
                op: BinaryOperator::Add,
                ..
            }
        )
    })
}

fn op_offset(ir: &IrFunction, wanted: impl Fn(&IrOp) -> bool) -> usize {
    ir.blocks
        .iter()
        .flat_map(|block| &block.insts)
        .find(|inst| wanted(&inst.op))
        .expect("operation present")
        .bytecode_offset
}

/// An environment where the site's stack and the named locals have values.
fn env_for(
    ir: &IrFunction,
    offset: usize,
    stack: &[Value],
    locals: &[(&str, Value)],
) -> RuntimeEnv {
    let mut env = RuntimeEnv::new(ir.value_count, ir.locals.len());
    let site = ir.deopt_site(offset).expect("site");
    assert_eq!(site.stack.len(), stack.len(), "stack depth at the site");
    for (id, value) in site.stack.iter().zip(stack) {
        env.set_value(*id, value.clone());
    }
    for (index, local) in ir.locals.iter().enumerate() {
        if let Some((_, value)) = locals.iter().find(|(name, _)| *name == local.name) {
            env.set_local(js::jit::LocalId(index as u32), Some(value.clone()));
        }
    }
    env
}

/// Compiles `source` and returns the chunk, its first function's IR, and the
/// chunk's completion value (usually a function).
struct Compiled {
    chunk: Chunk,
    ir: IrFunction,
    value: Value,
}

fn compiled(source: &str) -> Compiled {
    let chunk = compile(&parse(source).unwrap()).unwrap();
    let ir = lower_function(&chunk.functions[0]).expect("lowers");
    let value = Vm::new().execute(&chunk).unwrap();
    Compiled { chunk, ir, value }
}

fn function_chunk(compiled: &Compiled) -> Arc<Chunk> {
    Arc::clone(&compiled.chunk.functions[0].chunk)
}

fn function_value(compiled: &Compiled) -> Function {
    match &compiled.value {
        Value::Function(function) => function.clone(),
        other => panic!("expected a function, got {other:?}"),
    }
}

// ------------------------------------------------------------------ guards

#[test]
fn type_guard_failure_resumes_in_the_vm_with_the_same_result() {
    let c = compiled("function f(a, b) { return a + b; } f");
    let offset = add_offset(&c.ir);
    let site = c.ir.deopt_site(offset).unwrap();
    let guards = [
        GuardPoint {
            guard: Guard::ValueType {
                value: site.stack[0],
                expected: ValueKind::Number,
            },
            deopt_offset: offset,
        },
        GuardPoint {
            guard: Guard::ValueType {
                value: site.stack[1],
                expected: ValueKind::Number,
            },
            deopt_offset: offset,
        },
    ];

    // Numbers satisfy the assumption: optimized code would continue.
    let numbers = env_for(
        &c.ir,
        offset,
        &[Value::Number(1.0), Value::Number(2.0)],
        &[("a", Value::Number(1.0)), ("b", Value::Number(2.0))],
    );
    assert_eq!(check_guards(&guards, &numbers), Ok(()));

    // A string breaks it.
    let args = [Value::String("x".into()), Value::Number(1.0)];
    let env = env_for(
        &c.ir,
        offset,
        &args,
        &[("a", args[0].clone()), ("b", args[1].clone())],
    );
    let failure = check_guards(&guards, &env).unwrap_err();
    assert_eq!(failure.index, 0);
    assert_eq!(failure.deopt_offset, offset);
    assert_eq!(
        failure.reason,
        GuardFailureReason::WrongType {
            expected: ValueKind::Number,
            found: ValueKind::String
        }
    );

    let mut context = FrameContext::new(function_chunk(&c));
    context.arguments = args.to_vec();
    let mut state = DeoptState::new(DeoptReason::GuardFailed(failure.clone()), budget());
    state.push_frame(c.ir.materialize_frame(offset, &env, context).unwrap());
    state.validate().unwrap();
    assert_eq!(state.frames[0].resume_offset, offset);
    assert_eq!(state.stack, args);

    assert_eq!(
        Vm::new().resume(state),
        run("function f(a, b) { return a + b; } f('x', 1)")
    );
    assert_eq!(
        run("function f(a, b) { return a + b; } f('x', 1)"),
        Ok(Value::String("x1".into()))
    );
}

#[test]
fn call_target_guard_failure_calls_the_actual_callee() {
    let c = compiled("function f(g, x) { return g(x); } f");
    let inc = compiled("function inc(x) { return x + 1; } inc");
    let dbl = compiled("function dbl(x) { return x * 2; } dbl");
    let offset = call_offset(&c.ir);
    let site = c.ir.deopt_site(offset).unwrap();
    let guard = GuardPoint {
        guard: Guard::CallTarget {
            callee: site.stack[0],
            expected: function_value(&inc),
        },
        deopt_offset: offset,
    };
    let actual = Value::Function(function_value(&dbl));
    let args = [actual.clone(), Value::Number(4.0)];
    let env = env_for(
        &c.ir,
        offset,
        &args,
        &[("g", args[0].clone()), ("x", args[1].clone())],
    );
    let failure = check_guards(std::slice::from_ref(&guard), &env).unwrap_err();
    assert_eq!(
        failure.reason,
        GuardFailureReason::WrongCallTarget {
            found: ValueKind::Function
        }
    );

    // The guard passes for the function it was specialized for.
    let matching = env_for(
        &c.ir,
        offset,
        &[Value::Function(function_value(&inc)), Value::Number(4.0)],
        &[],
    );
    assert_eq!(
        check_guards(std::slice::from_ref(&guard), &matching),
        Ok(())
    );

    let mut context = FrameContext::new(function_chunk(&c));
    context.arguments = args.to_vec();
    let mut state = DeoptState::new(DeoptReason::GuardFailed(failure), budget());
    state.push_frame(c.ir.materialize_frame(offset, &env, context).unwrap());
    assert_eq!(Vm::new().resume(state), Ok(Value::Number(8.0)));
}

#[test]
fn property_and_prototype_guards_observe_changes_without_side_effects() {
    let object = Object::new();
    object.set("x", Value::Number(1.0));
    let mut env = RuntimeEnv::new(2, 0);
    env.set_value(js::jit::ValueId(0), Value::Object(object.clone()));
    let own = Guard::Property {
        object: js::jit::ValueId(0),
        name: "x".into(),
        assumption: PropertyAssumption::OwnData,
    };
    let absent = Guard::Property {
        object: js::jit::ValueId(0),
        name: "y".into(),
        assumption: PropertyAssumption::Absent,
    };
    assert_eq!(own.check(&env), Ok(()));
    assert_eq!(absent.check(&env), Ok(()));

    // The property appears on the object: the absence guard now fails.
    object.set("y", Value::Number(2.0));
    assert_eq!(
        absent.check(&env),
        Err(GuardFailureReason::PropertyChanged { name: "y".into() })
    );
    // It also fails when a prototype gains it.
    let object = Object::new();
    env.set_value(js::jit::ValueId(0), Value::Object(object.clone()));
    let prototype = Object::new();
    object.set_prototype(Some(prototype.clone()));
    assert_eq!(absent.check(&env), Ok(()));
    prototype.set("y", Value::Null);
    assert!(absent.check(&env).is_err());

    let proto_guard = Guard::Prototype {
        object: js::jit::ValueId(0),
        expected: Some(prototype.clone()),
    };
    assert_eq!(proto_guard.check(&env), Ok(()));
    object.set_prototype(Some(Object::new()));
    assert_eq!(
        proto_guard.check(&env),
        Err(GuardFailureReason::PrototypeChanged)
    );

    // Non-objects and missing values fail explicitly.
    env.set_value(js::jit::ValueId(1), Value::Number(3.0));
    let not_object = Guard::Prototype {
        object: js::jit::ValueId(1),
        expected: None,
    };
    assert_eq!(
        not_object.check(&env),
        Err(GuardFailureReason::NotAnObject {
            found: ValueKind::Number
        })
    );
    let unset = Guard::ValueType {
        value: js::jit::ValueId(0),
        expected: ValueKind::Null,
    };
    assert_eq!(
        unset.check(&RuntimeEnv::new(1, 0)),
        Err(GuardFailureReason::MissingValue(js::jit::ValueId(0)))
    );
}

#[test]
fn objects_with_host_accessors_fail_property_guards_without_calling_the_getter() {
    let calls = Arc::new(AtomicUsize::new(0));
    let object = Object::new();
    let seen = Arc::clone(&calls);
    object.define_accessor(
        "x",
        Arc::new(move || {
            seen.fetch_add(1, Ordering::SeqCst);
            Ok(Value::Number(1.0))
        }),
        None,
    );
    let mut env = RuntimeEnv::new(1, 0);
    env.set_value(js::jit::ValueId(0), Value::Object(object));
    for assumption in [PropertyAssumption::OwnData, PropertyAssumption::Absent] {
        let guard = Guard::Property {
            object: js::jit::ValueId(0),
            name: "x".into(),
            assumption,
        };
        assert_eq!(guard.check(&env), Err(GuardFailureReason::HostHooks));
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "guards never run host code"
    );
}

#[test]
fn invalidated_code_fails_its_guard_and_stays_invalid() {
    let validity = CodeValidity::new();
    let guard = Guard::CodeValid(validity.clone());
    let env = RuntimeEnv::new(0, 0);
    assert_eq!(guard.check(&env), Ok(()));
    validity.invalidate();
    validity.invalidate();
    assert!(!validity.is_valid());
    assert_eq!(guard.check(&env), Err(GuardFailureReason::CodeInvalidated));
    assert_eq!(guard, Guard::CodeValid(validity.clone()));
    assert_ne!(guard, Guard::CodeValid(CodeValidity::new()));
}

#[test]
fn invalidated_code_resumes_in_the_vm() {
    // Invalidation while a call is in flight: the guard at the next safe
    // point fails and execution continues, correctly, in the VM.
    let c = compiled("function f(a, b) { return a * b + 1; } f");
    let offset = op_offset(&c.ir, |op| {
        matches!(
            op,
            IrOp::Binary {
                op: BinaryOperator::Multiply,
                ..
            }
        )
    });
    let validity = CodeValidity::new();
    validity.invalidate();
    let args = [Value::Number(6.0), Value::Number(7.0)];
    let env = env_for(
        &c.ir,
        offset,
        &args,
        &[("a", args[0].clone()), ("b", args[1].clone())],
    );
    let failure = check_guards(
        &[GuardPoint {
            guard: Guard::CodeValid(validity),
            deopt_offset: offset,
        }],
        &env,
    )
    .unwrap_err();
    let mut state = DeoptState::new(DeoptReason::GuardFailed(failure), budget());
    state.push_frame(
        c.ir.materialize_frame(offset, &env, FrameContext::new(function_chunk(&c)))
            .unwrap(),
    );
    assert_eq!(Vm::new().resume(state), Ok(Value::Number(43.0)));
}

// --------------------------------------------------------------- materialize

#[test]
fn every_reachable_instruction_has_a_safe_point() {
    let c = compiled(
        "function f(a, b) { let s = 0; while (a < b) { s = s + a; a = a + 1; } return s; } f",
    );
    let offsets: Vec<usize> = c.ir.deopt_sites.iter().map(|s| s.bytecode_offset).collect();
    assert!(
        offsets.windows(2).all(|pair| pair[0] < pair[1]),
        "sorted, unique"
    );
    for inst in c.ir.blocks.iter().flat_map(|block| &block.insts) {
        assert!(c.ir.deopt_site(inst.bytecode_offset).is_some());
    }
    assert!(c.ir.deopt_site(10_000).is_none());
    c.ir.verify().unwrap();
}

#[test]
fn uninitialized_locals_materialize_as_uninitialized() {
    let c = compiled("function f() { let s = 1; return s; } f");
    let offset = op_offset(&c.ir, |op| matches!(op, IrOp::InitLocal { .. }));
    let env = RuntimeEnv::new(c.ir.value_count, c.ir.locals.len());
    // Pick the first InitLocal whose value is a constant on the site stack.
    let mut env = env;
    for id in &c.ir.deopt_site(offset).unwrap().stack {
        env.set_value(*id, Value::Number(1.0));
    }
    let frame =
        c.ir.materialize_frame(offset, &env, FrameContext::new(function_chunk(&c)))
            .unwrap();
    let slots = &frame.frame.scopes[0];
    assert!(
        slots
            .iter()
            .any(|slot| slot.value.is_none() && slot.kind == Some(VarKind::Let)),
        "a declared-but-uninitialized `let` keeps its kind and has no value: {slots:?}"
    );
}

#[test]
fn materialization_reports_bad_requests() {
    let c = compiled("function f(a, b) { return a + b; } f");
    let offset = add_offset(&c.ir);
    let context = || FrameContext::new(function_chunk(&c));
    let empty = RuntimeEnv::new(c.ir.value_count, c.ir.locals.len());
    assert!(matches!(
        c.ir.materialize_frame(offset, &empty, context()),
        Err(DeoptError::MissingValue(_))
    ));
    assert_eq!(
        c.ir.materialize_frame(9_999, &empty, context())
            .unwrap_err(),
        DeoptError::UnknownSite(9_999)
    );
    assert_eq!(
        c.ir.materialize_caller_frame(offset, &empty, context())
            .unwrap_err(),
        DeoptError::NotACall(offset)
    );
}

#[test]
fn verify_rejects_bad_deopt_sites() {
    let c = compiled("function f(a) { return a; } f");
    let mut unsorted = c.ir.clone();
    unsorted.deopt_sites.reverse();
    assert!(matches!(
        unsorted.verify(),
        Err(js::jit::VerifyError::BadDeoptSite { .. })
    ));
    let mut dangling = c.ir.clone();
    dangling.deopt_sites[0].stack.push(js::jit::ValueId(9_999));
    assert!(matches!(
        dangling.verify(),
        Err(js::jit::VerifyError::BadDeoptSite { .. })
    ));
}

// --------------------------------------------------------------- nested calls

#[test]
fn nested_frames_resume_through_the_callers() {
    let outer = compiled("function f(g, a) { let t = a + 1; return g(t) * 2; } f");
    let inner = compiled("function g(x) { return x + 10; } g");
    let g = function_value(&inner);

    // Optimized `f` called optimized `g`; `g` guards its Add and fails.
    let call = call_offset(&outer.ir);
    let outer_args = [Value::Function(g.clone()), Value::Number(4.0)];
    let outer_env = env_for(
        &outer.ir,
        call,
        &[Value::Function(g.clone()), Value::Number(5.0)],
        &[
            ("g", outer_args[0].clone()),
            ("a", outer_args[1].clone()),
            ("t", Value::Number(5.0)),
        ],
    );
    let add = add_offset(&inner.ir);
    let inner_env = env_for(
        &inner.ir,
        add,
        &[Value::Number(5.0), Value::Number(10.0)],
        &[("x", Value::Number(5.0))],
    );

    let mut outer_context = FrameContext::new(function_chunk(&outer));
    outer_context.arguments = outer_args.to_vec();
    let mut inner_context = FrameContext::new(function_chunk(&inner));
    inner_context.arguments = vec![Value::Number(5.0)];
    inner_context.callee = Some(g);

    let mut state = DeoptState::new(explicit(), budget());
    state.push_frame(
        outer
            .ir
            .materialize_caller_frame(call, &outer_env, outer_context)
            .unwrap(),
    );
    state.push_frame(
        inner
            .ir
            .materialize_frame(add, &inner_env, inner_context)
            .unwrap(),
    );
    state.validate().unwrap();
    assert_eq!(state.frames.len(), 2);
    assert_eq!(state.frames[0].resume_offset, call + 1);
    assert_eq!(state.frames[1].stack_base, 0, "caller's stack is empty");
    assert_eq!(state.stack, [Value::Number(5.0), Value::Number(10.0)]);

    assert_eq!(
        Vm::new().resume(state),
        run(
            "function g(x) { return x + 10; } function f(g, a) { let t = a + 1; return g(t) * 2; } f(g, 4)"
        )
    );
    assert_eq!(
        run(
            "function g(x) { return x + 10; } function f(g, a) { let t = a + 1; return g(t) * 2; } f(g, 4)"
        ),
        Ok(Value::Number(30.0))
    );
}

#[test]
fn caller_operands_beneath_the_call_are_preserved() {
    // `1 + g(2)`: the pending `1` stays on the caller's stack under the call.
    let outer = compiled("function f(g) { return 1 + g(2); } f");
    let inner = compiled("function g(x) { return x * 3; } g");
    let g = function_value(&inner);
    let call = call_offset(&outer.ir);
    let outer_env = env_for(
        &outer.ir,
        call,
        &[
            Value::Number(1.0),
            Value::Function(g.clone()),
            Value::Number(2.0),
        ],
        &[("g", Value::Function(g.clone()))],
    );
    let site_stack_len = outer.ir.deopt_site(call).unwrap().stack.len();
    assert_eq!(site_stack_len, 3);
    let mul = op_offset(&inner.ir, |op| {
        matches!(
            op,
            IrOp::Binary {
                op: BinaryOperator::Multiply,
                ..
            }
        )
    });
    let inner_env = env_for(
        &inner.ir,
        mul,
        &[Value::Number(2.0), Value::Number(3.0)],
        &[("x", Value::Number(2.0))],
    );
    let mut outer_context = FrameContext::new(function_chunk(&outer));
    outer_context.arguments = vec![Value::Function(g.clone())];
    let mut inner_context = FrameContext::new(function_chunk(&inner));
    inner_context.arguments = vec![Value::Number(2.0)];
    inner_context.callee = Some(g);
    let mut state = DeoptState::new(explicit(), budget());
    state.push_frame(
        outer
            .ir
            .materialize_caller_frame(call, &outer_env, outer_context)
            .unwrap(),
    );
    state.push_frame(
        inner
            .ir
            .materialize_frame(mul, &inner_env, inner_context)
            .unwrap(),
    );
    assert_eq!(state.frames[1].stack_base, 1);
    assert_eq!(Vm::new().resume(state), Ok(Value::Number(7.0)));
}

// ------------------------------------------------------------------ exceptions

fn hand_chunk(code: Vec<Instruction>, constants: Vec<Value>) -> Chunk {
    let mut chunk = Chunk::new();
    chunk.constants = constants;
    chunk.names = vec!["x".into()];
    for instruction in code {
        chunk.emit(instruction);
    }
    chunk
}

fn single_frame(chunk: &Chunk, offset: usize, stack: Vec<Value>) -> DeoptState {
    let mut state = DeoptState::new(explicit(), budget());
    state.stack = stack;
    state.frames.push(FrameState {
        chunk: Arc::new(chunk.clone()),
        resume_offset: offset,
        scopes: Vec::new(),
        stack_base: 0,
        this: Some(Value::Undefined),
        arguments: Vec::new(),
        callee: None,
        new_target: None,
        method_without_receiver: false,
        mode: ReturnKind::Call,
    });
    state
}

#[test]
fn errors_after_resume_keep_their_category_and_message() {
    let c = compiled("function f(g) { return g(1); } f");
    let offset = call_offset(&c.ir);
    let env = env_for(
        &c.ir,
        offset,
        &[Value::Number(3.0), Value::Number(1.0)],
        &[("g", Value::Number(3.0))],
    );
    let mut context = FrameContext::new(function_chunk(&c));
    context.arguments = vec![Value::Number(3.0)];
    let mut state = DeoptState::new(explicit(), budget());
    state.push_frame(c.ir.materialize_frame(offset, &env, context).unwrap());
    let resumed = Vm::new().resume(state).unwrap_err();
    let reference = run("function f(g) { return g(1); } f(3)").unwrap_err();
    assert_eq!(resumed.category, JsErrorCategory::Runtime);
    assert_eq!(resumed.category, reference.category);
    assert_eq!(resumed.message, reference.message);
}

fn try_chunk() -> Chunk {
    // try { 3(1) } catch { "caught" }, with the call at offset 3.
    hand_chunk(
        vec![
            Instruction::EnterTry(5),
            Instruction::Constant(0),
            Instruction::Constant(1),
            Instruction::Call(1),
            Instruction::Return,
            Instruction::Pop,
            Instruction::Constant(2),
            Instruction::Return,
        ],
        vec![
            Value::Number(3.0),
            Value::Number(1.0),
            Value::String("caught".into()),
        ],
    )
}

#[test]
fn a_resumed_frame_still_honors_its_exception_handler() {
    let chunk = try_chunk();
    let mut state = single_frame(&chunk, 3, vec![Value::Number(3.0), Value::Number(1.0)]);
    state.handlers.push(HandlerState {
        target: 5,
        frame_depth: 0,
        stack_height: 0,
        scope_depth: 0,
    });
    state.validate().unwrap();
    assert_eq!(Vm::new().resume(state), Ok(Value::String("caught".into())));
    assert_eq!(
        Vm::new().execute(&chunk),
        Ok(Value::String("caught".into()))
    );

    // Without the handler record the same error would escape: the record is
    // what carries the protection across the deoptimization.
    let state = single_frame(&chunk, 3, vec![Value::Number(3.0), Value::Number(1.0)]);
    assert_eq!(
        Vm::new().resume(state).unwrap_err().category,
        JsErrorCategory::Runtime
    );
}

#[test]
fn an_inner_frame_error_unwinds_to_the_callers_handler() {
    let inner = compiled("function g(x) { return x(); } g");
    let g = function_value(&inner);
    let outer = hand_chunk(
        vec![
            Instruction::EnterTry(5),
            Instruction::Constant(0),
            Instruction::Constant(1),
            Instruction::Call(1),
            Instruction::Return,
            Instruction::Pop,
            Instruction::Constant(2),
            Instruction::Return,
        ],
        vec![
            Value::Function(g.clone()),
            Value::Number(1.0),
            Value::String("caught".into()),
        ],
    );
    assert_eq!(
        Vm::new().execute(&outer),
        Ok(Value::String("caught".into()))
    );

    let call = call_offset(&inner.ir);
    let inner_env = env_for(
        &inner.ir,
        call,
        &[Value::Number(1.0)],
        &[("x", Value::Number(1.0))],
    );
    let mut inner_context = FrameContext::new(function_chunk(&inner));
    inner_context.arguments = vec![Value::Number(1.0)];
    inner_context.callee = Some(g);

    let mut state = single_frame(&outer, 4, Vec::new());
    state.push_frame(
        inner
            .ir
            .materialize_frame(call, &inner_env, inner_context)
            .unwrap(),
    );
    state.handlers.push(HandlerState {
        target: 5,
        frame_depth: 0,
        stack_height: 0,
        scope_depth: 0,
    });
    state.validate().unwrap();
    assert_eq!(Vm::new().resume(state), Ok(Value::String("caught".into())));
}

#[test]
fn thrown_values_survive_resume() {
    let chunk = hand_chunk(
        vec![Instruction::Constant(0), Instruction::Throw],
        vec![Value::Number(7.0)],
    );
    let error = Vm::new()
        .resume(single_frame(&chunk, 1, vec![Value::Number(7.0)]))
        .unwrap_err();
    assert_eq!(error.category, JsErrorCategory::Thrown);
    assert_eq!(error.thrown, Some(Value::Number(7.0)));
    assert_eq!(Vm::new().execute(&chunk).unwrap_err(), error);
}

// -------------------------------------------------------------------- limits

#[test]
fn the_step_budget_carries_across_deoptimization() {
    let c = compiled("function f(a, b) { return a + b; } f");
    let offset = add_offset(&c.ir);
    let args = [Value::Number(1.0), Value::Number(2.0)];
    let resume_with = |steps: u64| {
        let env = env_for(
            &c.ir,
            offset,
            &args,
            &[("a", args[0].clone()), ("b", args[1].clone())],
        );
        let mut state = DeoptState::new(explicit(), RemainingBudget { steps, ..budget() });
        state.push_frame(
            c.ir.materialize_frame(offset, &env, FrameContext::new(function_chunk(&c)))
                .unwrap(),
        );
        Vm::new().resume(state)
    };
    // `Binary` and `Return` remain: exactly two steps.
    assert_eq!(resume_with(2), Ok(Value::Number(3.0)));
    let error = resume_with(1).unwrap_err();
    assert_eq!(error.category, JsErrorCategory::Limit);
    assert_eq!(error.message, "Script exceeded the evaluation step limit");
}

#[test]
fn the_loop_budget_carries_across_deoptimization() {
    let chunk = hand_chunk(vec![Instruction::Jump(0)], vec![]);
    let mut state = single_frame(&chunk, 0, Vec::new());
    state.budget.loop_iterations = 3;
    let error = Vm::new().resume(state).unwrap_err();
    assert_eq!(error.category, JsErrorCategory::Limit);
    assert_eq!(error.message, "Script exceeded the loop iteration limit");
}

#[test]
fn the_call_depth_limit_applies_to_calls_made_after_resume() {
    let inc = compiled("function inc(x) { return x + 1; } inc");
    let chunk = hand_chunk(
        vec![
            Instruction::Constant(0),
            Instruction::Constant(1),
            Instruction::Call(1),
            Instruction::Return,
        ],
        vec![Value::Function(function_value(&inc)), Value::Number(1.0)],
    );
    let stack = || vec![Value::Function(function_value(&inc)), Value::Number(1.0)];
    let mut allowed = single_frame(&chunk, 2, stack());
    allowed.budget.call_depth_limit = 100;
    assert_eq!(Vm::new().resume(allowed), Ok(Value::Number(2.0)));

    let mut limited = single_frame(&chunk, 2, stack());
    limited.budget.call_depth_limit = 1;
    let error = Vm::new().resume(limited).unwrap_err();
    assert_eq!(error.category, JsErrorCategory::Limit);
    assert_eq!(error.message, "Maximum call stack size exceeded");
}

#[test]
fn limit_errors_are_not_caught_after_resume() {
    let chunk = hand_chunk(
        vec![
            Instruction::EnterTry(2),
            Instruction::Jump(1),
            Instruction::Pop,
            Instruction::Return,
        ],
        vec![],
    );
    let mut state = single_frame(&chunk, 1, Vec::new());
    state.budget.steps = 5;
    state.handlers.push(HandlerState {
        target: 2,
        frame_depth: 0,
        stack_height: 0,
        scope_depth: 0,
    });
    let error = Vm::new().resume(state).unwrap_err();
    assert_eq!(error.category, JsErrorCategory::Limit);
}

// ----------------------------------------------------------------- validation

#[test]
fn invalid_states_are_rejected_before_running() {
    let chunk = hand_chunk(vec![Instruction::Return], vec![]);
    let good = || single_frame(&chunk, 0, Vec::new());
    assert_eq!(good().validate(), Ok(()));

    let mut none = good();
    none.frames.clear();
    assert_eq!(none.validate(), Err(DeoptError::NoFrames));

    let mut offset = good();
    offset.frames[0].resume_offset = 1;
    assert_eq!(
        offset.validate(),
        Err(DeoptError::BadResumeOffset { frame: 0 })
    );

    let mut base = good();
    base.frames[0].stack_base = 1;
    assert_eq!(base.validate(), Err(DeoptError::BadStackBase { frame: 0 }));

    let mut handler = good();
    handler.handlers.push(HandlerState {
        target: 0,
        frame_depth: 3,
        stack_height: 0,
        scope_depth: 0,
    });
    assert_eq!(handler.validate(), Err(DeoptError::BadHandler { index: 0 }));

    let other = compiled("function f() { return 1; } f");
    let mut callee = good();
    callee.frames[0].callee = Some(function_value(&other));
    assert_eq!(
        callee.validate(),
        Err(DeoptError::CalleeMismatch { frame: 0 })
    );

    let error = Vm::new().resume(none).unwrap_err();
    assert_eq!(error.category, JsErrorCategory::Runtime);
    assert!(error.message.starts_with("invalid deoptimization state"));
}
