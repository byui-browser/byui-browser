# Execution mode migration

`eval_with_mode` provides a controlled bytecode boundary. `Automatic` compiles
once per script and runs a successful chunk in the VM. It falls back to the
tree-walk interpreter only when the compiler returns its explicit unsupported
syntax result. Compilation diagnostics and VM runtime or limit errors are
returned; they never trigger a second evaluation.

`eval` and `eval_with_limits` use that same Automatic path for every source
length. The bytecode compiler runs on the shared engine stack and checks a
measured stack budget while lowering the AST, so long page scripts stay on the
VM instead of being forced onto the tree-walk interpreter by a size heuristic.
Compile-time stack exhaustion is reported as a limit error.

Compiled chunks support top-level function declarations, ordered argument
evaluation, parameters, returns, recursion, and class methods. Functions that
capture enclosing local bindings and nested or block function declarations are
currently unsupported by the compiler. `Automatic` falls back to the
interpreter for those constructs. Each VM call uses a frame with its own chunk,
instruction pointer, operand-stack base, and function scope. Call depth is
bounded by `ExecutionLimits::call_depth_limit`.

Exceptions (`throw`, `try`/`catch`/`finally`) and loop control (`break`,
`continue` in `while`) compile to handler instructions and are resolved
entirely inside the VM; see the `bytecode` module documentation for the
design. The tree-walk interpreter implements the same semantics so
`Realm` scripts and the `Automatic` fallback behave identically, and
`tests/exceptions.rs` compares the two engines. Limit errors are never
catchable and skip `finally` blocks in both engines.

`Interpreter` remains available for differential comparisons. `Bytecode`
requires the VM path. Realm scripts run on the persistent bytecode VM by
default: free-name `typeof` uses `TypeofUnresolved`, and top-level
`DeclareGlobal` bindings are instantiated atomically against `GlobalState`
before the chunk runs. The tree-walk remains only for constructs the compiler
has not lowered yet.

The Sprint 6 JIT contract builds on this boundary and is documented in
[`jit-architecture.md`](jit-architecture.md). In particular, JIT compilation
must preserve the VM's frame/stack state, error categories, host boundaries,
and execution limits; unsupported optimized paths return to the VM rather than
re-evaluating source.

Track migration by extending `crates/js/tests/differential.rs` with programs
that compile successfully and asserting interpreter/VM completion values,
error categories, and shared-object effects. Keep unsupported constructs in a
separate fallback-boundary list and move each to the VM corpus as compiler
support lands. The current bytecode subset and VM execution tests are in
`crates/js/tests/bytecode.rs`.
