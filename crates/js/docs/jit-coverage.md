# Sprint 6 JIT correctness and performance coverage

The regression gate is `tests/jit_coverage.rs`. It compares the tree-walk
interpreter, bytecode VM, and a VM with the portable JIT backend enabled. The
comparison includes values, error category/message/thrown value, JavaScript
object mutation observed through a persistent host object, loops, calls,
exceptions, closures, property access, and execution limits. Host callbacks are
checked through a persistent `Realm`, including callback count and returned
value. The gate currently contains five deterministic tests.

The portable backend is deliberately safe Rust and currently declines at the
VM adapter boundary. A declined call is still a JIT-tier decision and must
fall back without changing semantics. `jit_deopt_resume.rs` and
`jit_deopt.rs` cover completed scripted-backend execution, mid-call
deoptimization, guard failure, effect ordering, and invalid exits.

The currently supported native-image subset is effect-free constants,
arguments, locals, unary/binary arithmetic and control flow. Calls, globals,
properties, strings, captures/closures, exceptions, iterators, `in`, and
`instanceof` remain explicit VM fallbacks. No test requires x86-64, AArch64,
or another CPU feature; target-specific native tests are represented as
structured unsupported-target cases.

## Benchmarks

`tests/jit_benchmarks.rs` covers hot loops, numeric arithmetic, property access,
calls, and cold-code overhead. Run it explicitly:

```text
cargo test --release -p js --test jit_benchmarks -- --ignored --nocapture
```

It prints nanoseconds for a fixed number of repetitions and makes no timing
assertions. Results are indicative only: use the same Rust toolchain, release
profile, workload, and machine when comparing future sprints. The
`jit-enabled` line includes tier selection and any required VM fallback, so it
must not be described as native-code speed until the adapter executes a
compiled artifact.

The existing `jit_deopt.rs` and `jit_deopt_resume.rs` suites remain part of the
JIT regression gate. Together they cover guard failure, invalidation,
deoptimization state reconstruction, exceptions, and execution-budget
continuation. Run all JIT integration tests with:

```text
cargo test -p js --test jit_deopt --test jit_deopt_resume --test jit_ir --test jit_native --test jit_osr --test jit_profiling --test jit_vm_integration
```
