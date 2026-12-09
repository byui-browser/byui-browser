# JIT architecture and execution contract

This document is the Sprint 6 implementation contract for the JavaScript JIT.
It is intentionally limited to the `crates/js` boundary. The first JIT must
be an execution tier behind the existing parser, bytecode compiler, `Vm`,
`Realm`, and host-function APIs; it must not create a second JavaScript
runtime.

The design has three goals:

1. preserve the observable behavior of the interpreter and bytecode VM;
2. make unsupported or unsafe optimization choices return to the VM without
   rerunning JavaScript source; and
3. let follow-up work proceed independently by keeping the IR, compiler,
   runtime integration, and tests behind explicit contracts.

## Current engine boundary

The supported execution path is:

```text
source -> parser/AST -> bytecode::Chunk -> Vm -> Value/JsError
                                      \-> future JIT tier
```

`Chunk` is immutable compiled input. Its instruction offsets, constants,
binding names, function templates, and optional source locations are the
stable inputs to the JIT. The JIT may cache derived data, but it must never
mutate a `Chunk` or change the bytecode VM's stack effects.

`ExecutionMode::Automatic` remains the policy entry point. During Sprint 6 it
continues to compile once, execute through the VM, and use the tree-walk
interpreter only for an explicitly unsupported compiler construct. A runtime,
host, thrown, or execution-limit error is returned to the caller and must not
cause a second evaluation.

## Execution tiers

### Tier 0: interpreter fallback

The tree-walk interpreter is the correctness fallback for syntax the bytecode
compiler has not lowered. It is also the emergency fallback for a JIT compile
request that cannot produce safe code. Fallback is selected before entering
compiled code or at a deoptimization point; it is not a restart of the source
program.

### Tier 1: bytecode VM baseline

The VM is the baseline tier and the source of truth for bytecode semantics. It
owns the operand stack, call frames, lexical scopes, exception handlers,
iterators, persistent globals, host calls, and execution-limit accounting.

Every compiled function begins here. The baseline tier supplies the execution
state that a future optimized tier must be able to reconstruct:

- current function template and bytecode offset;
- operand stack values and frame stack base;
- `this`, arguments, constructor state, and captured bindings;
- lexical scope slots and active iterators;
- active exception-handler target and restored stack/scope depths; and
- remaining step, loop-iteration, and call-depth budgets.

### Tier 2: JIT-compiled code

The JIT is an optimization of a bytecode function, not a new callable kind.
The first version should compile only a closed, proven subset and retain a
pointer to its source `Chunk` and function identity. A compiled artifact must
carry:

- the bytecode/function identity used to create it;
- the supported assumptions and guard set;
- entry and deoptimization metadata;
- the native code lifetime owner; and
- the code-generation backend/platform identifier.

The optimized tier is entered only after profiling requests promotion and the
artifact passes validation. If any guard, support check, or resource check
fails, execution transfers to the VM at a recorded safe point.

## First supported JIT subset

The first backend should target straight-line and structured control-flow
functions that already compile and execute correctly in the VM:

- numeric and boolean constants;
- local and parameter loads/stores with initialized slots;
- unary operators whose VM semantics are total;
- numeric arithmetic and comparisons;
- conditional branches and bounded loops;
- direct returns;
- calls that cross back through the VM call boundary; and
- named property reads only when the receiver/property assumptions are
  explicitly guarded.

The initial subset must preserve left-to-right evaluation and the exact VM
stack contract. It should not claim support for an operation merely because a
native instruction exists; JavaScript coercion, prototype lookup, exceptions,
host callbacks, and observable side effects are part of the operation.

The following remain VM/interpreter-only until a later issue defines their
guards and deoptimization state:

- closures or nested functions with captured mutable bindings;
- dynamic code generation (`eval`, `Function`, modules, workers, imports);
- generators, async execution, promises, and resumable continuations;
- `try`/`catch`/`finally` and `throw` inside optimized regions unless every
  handler edge has deoptimization metadata;
- `for...in`, `for...of`, spread, proxies, and iteration with user callbacks;
- class construction, `super`, accessors, setters, and prototype mutation;
- host functions or host properties without a stable invalidation contract;
- regular expressions and built-ins whose behavior is not represented by a
  stable JS-crate runtime contract; and
- any instruction, value kind, target platform, or CPU feature the backend
  cannot validate.

Unsupported behavior is an explicit result. It must never be silently
approximated, and an unsupported JIT decision must leave the VM able to
continue from the same logical JavaScript state.

## Guards and deoptimization contract

An optimized artifact may assume only facts represented by guards. The first
guard families are:

- value representation/type;
- function identity and callable kind;
- object shape and property location;
- prototype identity where lookup depends on it;
- bytecode/function identity and artifact generation; and
- host/runtime configuration relevant to the operation.

Guards must be side-effect free. A guard failure must not consume a value,
perform a property write, call user code, or advance an observable iterator.
The failure records a deoptimization reason and transfers to a VM safe point.

A deoptimization point must describe how to rebuild the VM frame, including
the bytecode offset, operand values in VM order, lexical slots, receiver,
arguments, captures, active handlers, and remaining limits. If the JIT cannot
describe that state, it cannot optimize across that point.

Errors follow the existing categories in `JsErrorCategory`. Runtime, host,
and thrown errors may be handled by JavaScript handlers when the VM contract
allows it. Syntax and limit errors are not converted into ordinary fallback;
they return to the host exactly as they do today.

A running backend reports a guard failure with `BackendOutcome::Deoptimized`,
carrying a safe-point identity and the materialized frame state. The VM
validates it and continues from it, or fails closed with a
`JsErrorCategory::Jit` error; see `jit-vm-integration.md`.

## Native code ownership and safety

All executable-memory ownership belongs inside `crates/js`. The public engine
API should expose an opaque compiled-artifact handle, not a raw function
pointer or writable executable-memory address. The owner is responsible for:

- keeping generated code alive while it is callable;
- preventing execution after invalidation;
- synchronizing invalidation with active calls;
- releasing code and metadata deterministically; and
- reporting unsupported platforms, allocation failures, and code-generation
  failures as structured JS-engine errors.

The initial implementation must remain safe Rust. Any future executable-memory
or backend dependency must be isolated behind a small internal adapter and
reviewed for platform, licensing, and failure behavior before it is enabled.
No JIT artifact may outlive the `Chunk`, function identity, runtime assumptions,
or host state it relies on.

### Implementation status (issue #496)

`jit::native` implements this section without `unsafe`: `CodeMemory` enforces
the writable/executable/released lifecycle, `NativeCode` refuses to run after
invalidation and waits for in-flight calls before scrubbing, and only a
portable image target is supported. Machine-code targets return
`BackendError::UnsupportedTarget`. See `docs/adr/0001-jit-native-backend.md`
for the dependency and licensing decision.

## Calling convention and host boundary

The internal compiled-code calling convention should be explicit before code
emission begins. Conceptually it is:

```text
enter(context, function_id, vm_state) -> continue | return | deopt | error
```

`vm_state` is owned by the VM and contains the current frame/stack contract;
the JIT may borrow it only for the duration of the call. A compiled function
does not directly manipulate host objects or bypass `Value` semantics. Calls
to JavaScript functions, host functions, property accessors, allocation,
exceptions, and operations outside the supported subset return through VM
helpers.

The concrete convention implemented by `jit::native` is
`execute(args, fuel) -> Exit::Return(value) | Exit::Deopt { bytecode_offset,
reason }`. Compiled code has no host or script calls and never raises a
JavaScript error: anything that could is a deopt, and the VM re-runs the call
from the start (valid because compiled code has no observable effects). The
full contract is in the `jit::native` module docs.

Host functions continue to use the existing `HostFunction` result boundary:
`JsResult<Value>`. A host callback may return a value or any existing
`JsErrorCategory`; the JIT must preserve that result and must not catch or
rewrite it unless the VM would do so at the same bytecode boundary.

## Profiling, promotion, and invalidation

Profiling belongs to the JS crate and must be deterministic in tests. Counters
are associated with stable bytecode/function identities, are bounded, and do
not depend on wall-clock timing. The initial policy is:

1. execute in the VM baseline tier;
2. record function/loop execution counts at low overhead;
3. request promotion when a configurable threshold is reached;
4. compile and validate the closed supported subset; and
5. keep using the VM when compilation is unsupported or fails.

The cache key must include the function identity and every assumption that can
change its behavior. Invalidation removes or retires artifacts when bytecode,
prototype/shape assumptions, host configuration, realm state, or backend
generation changes. Existing active calls finish through their validated
artifact or deopt at a safe point; new calls must not enter an invalidated
artifact.

## Limits, errors, and observability

The JIT must consume the same `ExecutionLimits` budget as the VM:
`step_limit`, `loop_iteration_limit`, and `call_depth_limit`. Native loops
must have a bounded accounting point; a JIT optimization that cannot charge
work accurately is not eligible for the first tier.

The following outcomes are observable and must remain stable across tiers:

- completion `Value`, including object identity and array order;
- thrown values and `JsErrorCategory`;
- source location when the bytecode has one;
- host callback order and returned errors;
- mutations to realm globals and shared objects; and
- execution-limit exhaustion.

## Work breakdown and readiness checklist

The Sprint 6 follow-up issues map to this contract:

- [#492](https://github.com/byui-browser/byui-browser/issues/492): define the
  IR and bytecode-to-IR lowering invariants;
- [#493](https://github.com/byui-browser/byui-browser/issues/493): define guard,
  deoptimization, and VM fallback records;
- [#494](https://github.com/byui-browser/byui-browser/issues/494): integrate
  artifacts, cache keys, and invalidation with `Vm`;
- [#495](https://github.com/byui-browser/byui-browser/issues/495): add bounded
  deterministic profiling and tier-up policy;
- [#496](https://github.com/byui-browser/byui-browser/issues/496): choose and
  isolate a memory-safe native code backend; and
- [#497](https://github.com/byui-browser/byui-browser/issues/497): add
  differential correctness, deoptimization, and benchmark coverage.

Before the first implementation PR, the author should be able to answer yes
to each of these questions:

- Is the supported bytecode subset listed and tested?
- Can every optimized exit rebuild a valid VM frame?
- Are host calls and errors routed through existing JS-crate boundaries?
- Are limits charged equivalently to the VM?
- Can every cached artifact be invalidated and safely retired?
- Does unsupported behavior preserve VM/interpreter fallback?
- Is the change contained in `crates/js` or is a boundary exception explicitly
  justified?
