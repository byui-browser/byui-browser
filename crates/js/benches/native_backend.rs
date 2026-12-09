//! Benchmarks for the production native backend, reported as three separate
//! sections so a regression in one cannot hide behind another:
//!
//! 1. **Cold compilation**: lowering-to-image cost, per function.
//! 2. **Warm optimized execution**: calls that run compiled code, against the
//!    same program in the baseline VM.
//! 3. **Fallback overhead**: calls the backend declines, against the VM with no
//!    engine at all. This is the price of *attempting* optimization.
//!
//! Run with `cargo bench -p js --bench native_backend`. It uses only `std`
//! (`harness = false`), takes the median of several samples, and prints
//! nanoseconds per operation. Numbers depend on the machine; compare sections
//! on one machine, not across machines.

use js::bytecode::{Chunk, compile};
use js::jit::{CodeValidity, JitEngine, NativeBackend, TargetArch, TierPolicy, lower_function};
use js::runtime::ExecutionLimits;
use js::{Value, Vm, parse};
use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;

const SAMPLES: usize = 7;

/// Median wall time, in nanoseconds per `ops` operations of `work`.
fn measure(ops: u64, mut work: impl FnMut()) -> f64 {
    work(); // warm caches and any lazy initialization
    let mut samples: Vec<f64> = (0..SAMPLES)
        .map(|_| {
            let start = Instant::now();
            work();
            start.elapsed().as_nanos() as f64 / ops as f64
        })
        .collect();
    samples.sort_by(f64::total_cmp);
    samples[SAMPLES / 2]
}

fn chunk(source: &str) -> Chunk {
    compile(&parse(source).expect("parses")).expect("compiles")
}

fn run(chunk: &Chunk, engine: Option<&JitEngine>) -> Value {
    let mut vm = Vm::new();
    vm.set_jit_engine(engine.cloned());
    vm.execute_with_limits(
        chunk,
        ExecutionLimits {
            step_limit: u64::MAX,
            loop_iteration_limit: u64::MAX,
            ..ExecutionLimits::default()
        },
    )
    .expect("benchmark program runs")
}

fn native_engine(backend: &NativeBackend) -> JitEngine {
    JitEngine::with_backend(
        TierPolicy {
            promote_after_calls: 1,
            ..TierPolicy::default()
        },
        Arc::new(backend.clone()),
    )
}

fn main() {
    let backend = NativeBackend::new(TargetArch::Portable).expect("portable target");

    println!(
        "native backend benchmarks (target {:?})\n",
        backend.target()
    );

    // 1. Cold compilation ---------------------------------------------------
    println!("1. cold compilation (IR -> sealed image)");
    for (name, source) in [
        (
            "small   (a * b + 1)",
            "function f(a, b) { return a * b + 1; }",
        ),
        (
            "loop     (sum to n)",
            "function f(n) { let t = 0; let k = 0; while (k < n) { t = t + k; k = k + 1; } return t; }",
        ),
        (
            "branchy  (nested ternaries)",
            "function f(a, b) { return a < b ? (a < 0 ? -a : a) : (b < 0 ? -b : b) + (a && b ? 1 : 2); }",
        ),
    ] {
        let unit = chunk(source);
        let ir = lower_function(&unit.functions[0]).expect("lowers");
        let bytes = backend
            .compile(&ir, CodeValidity::new())
            .expect("compiles")
            .code_len();
        let iterations = 2_000;
        let ns = measure(iterations, || {
            for _ in 0..iterations {
                black_box(
                    backend
                        .compile(black_box(&ir), CodeValidity::new())
                        .expect("compiles"),
                );
            }
        });
        println!("   {name:<30} {ns:>10.0} ns/compile  ({bytes} byte image)");
    }

    // 2. Warm optimized execution -------------------------------------------
    println!("\n2. warm optimized execution (compiled once, then called repeatedly)");
    let calls = 20_000u64;
    for (name, source) in [
        (
            "arithmetic call",
            format!(
                "function f(a, b) {{ return a * b + 1; }} \
                 let s = 0; let i = 0; while (i < {calls}) {{ s = s + f(i, 2); i = i + 1; }} s"
            ),
        ),
        (
            "loop inside the call",
            format!(
                "function f(n) {{ let t = 0; let k = 0; while (k < n) {{ t = t + k; k = k + 1; }} return t; }} \
                 let s = 0; let i = 0; while (i < {calls}) {{ s = s + f(20); i = i + 1; }} s"
            ),
        ),
    ] {
        let unit = chunk(&source);
        let engine = native_engine(&backend);
        assert_eq!(run(&unit, Some(&engine)), run(&unit, None), "same result");
        let vm_ns = measure(calls, || {
            black_box(run(&unit, None));
        });
        let native_ns = measure(calls, || {
            black_box(run(&unit, Some(&engine)));
        });
        println!(
            "   {name:<24} vm {vm_ns:>8.0} ns/call   native {native_ns:>8.0} ns/call   native/vm {:.2}x",
            native_ns / vm_ns
        );
    }

    // 3. Fallback overhead --------------------------------------------------
    println!("\n3. fallback overhead (backend declines; the VM runs the call)");
    let source = format!(
        "function h(x) {{ return x + 1; }} function f(g, v) {{ return g(v); }} \
         let s = 0; let i = 0; while (i < {calls}) {{ s = s + f(h, i); i = i + 1; }} s"
    );
    let unit = chunk(&source);
    let engine = native_engine(&backend);
    assert_eq!(run(&unit, Some(&engine)), run(&unit, None), "same result");
    let plain = measure(calls, || {
        black_box(run(&unit, None));
    });
    let declined = measure(calls, || {
        black_box(run(&unit, Some(&engine)));
    });
    println!(
        "   rejected function (call)   no engine {plain:>8.0} ns/iter   engine+decline {declined:>8.0} ns/iter   overhead {:+.1}%",
        (declined / plain - 1.0) * 100.0
    );
    let stats = backend.stats();
    println!(
        "\nbackend: {} compiled, {} compile failures, {} completed, {} declined",
        stats.compiled, stats.compile_failures, stats.completed, stats.declined
    );
}
