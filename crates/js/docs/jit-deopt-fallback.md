# JIT guards, deoptimization, and VM fallback

This document defines the fallback boundary between optimized code and the
bytecode VM (issue #493). It refines `jit-architecture.md`; the types live in
`crates/js/src/jit` and the VM entry point is `Vm::resume`.

## The rule

Optimized code may continue only while every assumption it relies on is
checked by a **guard**. When a guard fails, execution does not restart and
does not skip work: the VM continues from a **safe point**, the moment just
before a bytecode instruction runs, and executes that instruction itself.

Three properties make this correct:

1. **Guards have no side effects.** Checking a guard never calls user code,
   host callbacks, or getters, never writes, and never consumes a value. An
   object with host accessors or property hooks fails property guards
   instead of being asked.
2. **A safe point precedes its instruction.** The guarded operation has not
   run, so the VM runs it exactly once. No effect is lost or repeated.
3. **The VM owns errors and limits.** After resume, exceptions unwind through
   the recorded handlers, nested calls use the VM call stack, and limits are
   charged from the recorded remainder. Optimized code never catches or
   rewrites an error the VM would have produced.

## Guards (`jit::Guard`)

| Guard | Assumption |
| --- | --- |
| `ValueType` | a value has a given representation (`ValueKind`) |
| `CallTarget` | a callee is exactly one function (identity) |
| `Property` | an object has an own data property, or no such property anywhere on its prototype chain |
| `Prototype` | an object's prototype is exactly one object |
| `CodeValid` | the artifact was not invalidated (`CodeValidity::invalidate`) |

The runtime has no hidden classes, so "shape" assumptions are stated directly
as property and prototype facts. `check_guards` evaluates a list in order and
reports the first failure with the safe point to resume at.

## Deoptimization records

Static part, produced by lowering: `IrFunction::deopt_sites` has one
`DeoptSite` per reachable bytecode instruction, naming the IR values that form
the operand stack and the local behind each lexical slot.

Dynamic part, produced on failure: `IrFunction::materialize_frame` combines a
site with the backend's `RuntimeEnv` (concrete values) and a `FrameContext`
(`this`, arguments, callee, constructor state). For a call in progress,
`materialize_caller_frame` rebuilds the suspended caller: callee and arguments
removed from its stack, resuming after the call. `DeoptState::push_frame`
assembles frames outermost first; handlers and the remaining budget complete
the record. `DeoptState::validate` lists the invariants.

A `DeoptState` captures: bytecode offset per frame, operand stack, lexical
slots (value and declaration kind, with uninitialized bindings preserved),
`this`, arguments, callee, handlers (target, frame, stack height, scope
depth), and remaining steps, loop iterations, and call-depth limit.

## Resuming

`Vm::resume(state)` validates the state, rebuilds the VM, and runs. An invalid
state fails with a runtime error before any code executes.

A backend that is running a call inside a larger VM computation does not use
`Vm::resume` directly. It returns `BackendOutcome::Deoptimized(DeoptExit)`; the
VM splices the exit's frames onto its own call stack and continues, and an
invalid exit fails closed with a `JsErrorCategory::Jit` error. The obligations
and the validation order are in `jit-vm-integration.md` ("Deoptimizing
mid-call").

## Limits and errors

- Limit errors are never converted to fallback and are never catchable.
  Optimized code must charge the same steps, loop iterations, and call depth
  as the VM, or deoptimize before work it cannot charge. The record carries
  the exact remainder so the VM exhausts at the same instruction.
- Thrown, runtime, and host errors keep their category and value.
- An inconsistent exit is a contract violation, not a script error: it uses
  `JsErrorCategory::Jit`, which scripts cannot catch.

## Current limitations

- The production native backend never deoptimizes mid-call (its subset has no
  effects, so it declines and the VM restarts the call); tests play a
  mid-call backend by filling a
  `RuntimeEnv`. Lowering does not yet emit speculative guards.
- Iterators cannot be represented: a safe point may not be inside one.
- Captured mutable bindings are out of the first subset, so a frame's
  captures come from its callee function unchanged.
- `CallTarget` keeps the function alive; a weak reference is later work.
- `resume` with realm globals exists as a crate-internal entry point and is
  not yet wired to the realm.
