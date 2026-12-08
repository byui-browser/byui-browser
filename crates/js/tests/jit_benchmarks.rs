//! Deterministic JIT coverage benchmarks.
//!
//! Run with `cargo test --release -p js --test jit_benchmarks -- --ignored
//! --nocapture`.  These print measurements; they intentionally do not assert
//! timing thresholds because performance is machine- and build-dependent.

use js::bytecode::compile;
use js::jit::{JitEngine, NativeBackend, TargetArch, TierPolicy};
use js::{Vm, parse};
use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;

fn run(source: &str, jit: bool, repetitions: usize) -> u128 {
    let chunk = compile(&parse(source).unwrap()).unwrap();
    let engine = jit.then(|| {
        JitEngine::with_backend(
            TierPolicy {
                promote_after_calls: 1,
                promote_after_loop_iterations: 1,
                ..TierPolicy::default()
            },
            Arc::new(NativeBackend::new(TargetArch::Portable).unwrap()),
        )
    });
    let start = Instant::now();
    for _ in 0..repetitions {
        let mut vm = Vm::new();
        vm.set_jit_engine(engine.clone());
        black_box(vm.execute(&chunk).unwrap());
    }
    start.elapsed().as_nanos()
}

#[test]
#[ignore = "informational benchmark; run explicitly in release mode"]
fn jit_workload_matrix() {
    let cases = [
        (
            "hot-loop",
            "let s = 0; for (let i = 0; i < 100; i = i + 1) { s = s + i; } s",
        ),
        (
            "numeric-arithmetic",
            "function f(x) { return (x * 3 + 7) / 2; } f(11)",
        ),
        ("property-access", "let o = { value: 3 }; o.value + o.value"),
        ("calls", "function f(x) { return x + 1; } f(f(1))"),
        ("cold-code", "1 + 1"),
    ];
    for (name, source) in cases {
        let baseline = run(source, false, 100);
        let jit = run(source, true, 100);
        println!("{name}: vm={baseline} ns, jit-enabled={jit} ns");
    }
}
