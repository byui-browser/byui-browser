#![cfg(feature = "native-backend")]
//! Tests for the memory-safe native code emission backend (issue #496).

use js::ast::BinaryOperator;
use js::bytecode::compile;
use js::jit::{
    BackendError, CodeMemory, CodeValidity, Exit, ExitReason, IrBuilder, IrFunction, IrOp,
    MAX_CODE_BYTES, MemoryState, NativeBackend, TargetArch, Terminator, lower_function,
};
use js::{Value, parse};

fn first_function(source: &str) -> IrFunction {
    let chunk = compile(&parse(source).expect("parses")).expect("compiles");
    lower_function(&chunk.functions[0]).expect("lowers")
}

fn backend() -> NativeBackend {
    NativeBackend::new(TargetArch::Portable).unwrap()
}

fn run(source: &str, args: &[Value]) -> Exit {
    let code = backend()
        .compile(&first_function(source), CodeValidity::new())
        .expect("compiles natively");
    code.execute(args, 1_000_000).expect("runs")
}

fn n(value: f64) -> Value {
    Value::Number(value)
}

// ------------------------------------------------------------ code memory

#[test]
fn memory_is_writable_xor_executable() {
    let mut memory = CodeMemory::new();
    assert_eq!(memory.state(), MemoryState::Writable);
    assert!(matches!(
        memory.code(),
        Err(BackendError::InvalidMemoryState {
            operation: "execute",
            ..
        })
    ));
    memory.write(&[1, 2, 3]).unwrap();
    memory.seal().unwrap();
    assert_eq!(memory.state(), MemoryState::Executable);
    assert!(memory.write(&[4]).is_err(), "sealed memory is read-only");
    assert!(memory.seal().is_err(), "sealing twice is refused");
    assert_eq!(memory.code().unwrap(), &[1, 2, 3]);
}

#[test]
fn released_memory_is_scrubbed_and_never_usable() {
    let mut memory = CodeMemory::new();
    memory.write(&[7; 16]).unwrap();
    memory.seal().unwrap();
    memory.release();
    memory.release();
    assert_eq!(memory.state(), MemoryState::Released);
    assert!(memory.is_empty());
    assert!(memory.code().is_err());
    assert!(memory.write(&[1]).is_err());
    assert!(memory.seal().is_err());
}

#[test]
fn memory_refuses_oversized_images() {
    let mut memory = CodeMemory::new();
    memory.write(&vec![0; MAX_CODE_BYTES]).unwrap();
    assert!(matches!(
        memory.write(&[0]),
        Err(BackendError::CodeTooLarge { .. })
    ));
}

// ------------------------------------------------- targets and invalidation

#[test]
fn machine_code_targets_are_structured_errors() {
    for arch in [TargetArch::X86_64, TargetArch::Aarch64] {
        assert_eq!(
            NativeBackend::new(arch).unwrap_err(),
            BackendError::UnsupportedTarget(arch)
        );
    }
    assert!(TargetArch::Portable.is_supported());
    // The host target is either supported or reports a clear error.
    let _ = NativeBackend::new(TargetArch::host());
}

#[test]
fn invalidation_refuses_execution_and_releases_code() {
    let validity = CodeValidity::new();
    let code = backend()
        .compile(
            &first_function("function f(a) { return a + 1; }"),
            validity.clone(),
        )
        .unwrap();
    assert!(code.code_len() > 0);
    assert_eq!(code.execute(&[n(1.0)], 100).unwrap(), Exit::Return(n(2.0)));

    validity.invalidate();
    assert_eq!(code.execute(&[n(1.0)], 100), Err(BackendError::Invalidated));

    // Explicit invalidation also scrubs the image and is idempotent.
    let owned = backend()
        .compile(
            &first_function("function f() { return 1; }"),
            CodeValidity::new(),
        )
        .unwrap();
    owned.invalidate();
    owned.invalidate();
    assert!(!owned.is_valid());
    assert_eq!(owned.code_len(), 0);
    assert_eq!(owned.execute(&[], 100), Err(BackendError::Invalidated));
}

// ---------------------------------------------------- unsupported fallback

#[test]
fn calls_and_object_operators_are_unsupported_not_approximated() {
    // Lowering already keeps global calls out; a call through a parameter
    // reaches the backend, which must refuse it.
    let call = first_function("function f(g) { return g(); }");
    assert!(matches!(
        backend().compile(&call, CodeValidity::new()),
        Err(BackendError::UnsupportedInstruction { .. })
    ));

    // `instanceof` is lowered as generic IR, so the backend is the guard.
    let mut builder = IrBuilder::new("f", 2);
    let block = builder.new_block(0, 0);
    let lhs = builder.push(block, IrOp::Argument(0), 0).unwrap();
    let rhs = builder.push(block, IrOp::Argument(1), 1).unwrap();
    let result = builder
        .push(
            block,
            IrOp::Binary {
                op: BinaryOperator::InstanceOf,
                lhs,
                rhs,
            },
            2,
        )
        .unwrap();
    builder.terminate(block, Terminator::Return(result));
    let ir = builder.finish().unwrap();
    assert!(matches!(
        backend().compile(&ir, CodeValidity::new()),
        Err(BackendError::UnsupportedInstruction { offset: 2, .. })
    ));
}

#[test]
fn optimized_backend_adapter_is_attachable_and_declines() {
    use js::jit::{JitEngine, TierPolicy};
    let engine = JitEngine::with_backend(TierPolicy::default(), std::sync::Arc::new(backend()));
    assert!(engine.backend().is_some());
}

// ------------------------------------------------- differential execution

#[test]
fn matches_the_vm_on_arithmetic_branches_and_loops() {
    let cases: &[(&str, &[f64])] = &[
        ("function f(a, b) { return a * b + 2; }", &[3.0, 4.0]),
        ("function f(a) { return -a; }", &[5.0]),
        ("function f(a, b) { return a < b ? a : b; }", &[2.0, 9.0]),
        ("function f(a) { return a % 4 === 1; }", &[9.0]),
        ("function f(a) { return a >>> 1 | 3; }", &[-8.0]),
        ("function f(a) { return a ** 2; }", &[7.0]),
        (
            "function f(n) { let s = 0; for (let i = 0; i < n; i = i + 1) { s = s + i; } return s; }",
            &[10.0],
        ),
        (
            "function f(a, b) { let t = 0; while (b > 0) { t = t + a; b = b - 1; } return t; }",
            &[6.0, 7.0],
        ),
        ("function f(a) { return a && 5; }", &[0.0]),
    ];
    for (source, args) in cases {
        let args: Vec<Value> = args.iter().copied().map(n).collect();
        let call = args
            .iter()
            .map(|a| a.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let expected = js::eval(&format!("{source} f({call})")).expect("VM runs");
        assert_eq!(run(source, &args), Exit::Return(expected), "{source}");
    }
}

#[test]
fn strings_and_missing_arguments_follow_vm_semantics() {
    let source = "function f(a, b) { return a + b; }";
    let args = [Value::String("x".into())];
    let expected = js::eval("function f(a, b) { return a + b; } f('x')").unwrap();
    assert_eq!(run(source, &args), Exit::Return(expected));
}

// ------------------------------------------------------------ deoptimization

#[test]
fn objects_deopt_instead_of_running_user_code() {
    let object = js::eval("({ valueOf: function () { return 1; } })").unwrap();
    match run("function f(a) { return a + 1; }", &[object]) {
        Exit::Deopt { reason, .. } => assert_eq!(reason, ExitReason::NonPrimitiveOperand),
        other => panic!("expected deopt, got {other:?}"),
    }
}

#[test]
fn uninitialized_binding_deopts_for_the_vm_to_raise() {
    match run("function f() { { let x = x + 1; return x; } }", &[]) {
        Exit::Deopt { reason, .. } => assert_eq!(reason, ExitReason::UninitializedLocal),
        other => panic!("expected deopt, got {other:?}"),
    }
}

#[test]
fn fuel_bounds_infinite_loops() {
    let code = backend()
        .compile(
            &first_function("function f() { while (true) { } return 1; }"),
            CodeValidity::new(),
        )
        .unwrap();
    match code.execute(&[], 10_000).unwrap() {
        Exit::Deopt { reason, .. } => assert_eq!(reason, ExitReason::FuelExhausted),
        other => panic!("expected fuel exhaustion, got {other:?}"),
    }
}

#[test]
fn concurrent_calls_and_invalidation_never_run_released_code() {
    use std::sync::Arc;
    let code = Arc::new(
        backend()
            .compile(
                &first_function("function f(a) { return a + 1; }"),
                CodeValidity::new(),
            )
            .unwrap(),
    );
    let workers: Vec<_> = (0..4)
        .map(|_| {
            let code = Arc::clone(&code);
            std::thread::spawn(move || {
                for _ in 0..2000 {
                    match code.execute(&[n(1.0)], 100) {
                        Ok(exit) => assert_eq!(exit, Exit::Return(n(2.0))),
                        Err(error) => assert_eq!(error, BackendError::Invalidated),
                    }
                }
            })
        })
        .collect();
    code.invalidate();
    for worker in workers {
        worker.join().unwrap();
    }
}
