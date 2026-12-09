# JIT tier selection, code cache, and VM integration

This document describes how the bytecode VM chooses between execution tiers
and how compiled code is cached and retired (issue #494). It builds on
`jit-architecture.md`, `jit-deopt-fallback.md`, and the IR in `crates/js/src/jit`.
Everything lives in `crates/js`; no other crate changes.

## Tiers and the one policy

`TierPolicy::select` is the single place that picks a tier. It is pure and uses
call counts, never wall-clock time, so tests are deterministic.

| bytecode compiled | cached artifact | calls              | tier / action                      |
| ----------------- | --------------- | ------------------ | ---------------------------------- |
| no                | any             | any                | `Interpreter`                      |
| yes               | `Valid`         | any                | `Optimized`                        |
| yes               | `Rejected`      | any                | `Baseline`                         |
| yes               | `Missing`       | `>= promote_after` | `Optimized`, compile first         |
| yes               | `Missing`       | `< promote_after`  | `Baseline`                         |

- `Interpreter` is the existing `ExecutionMode::Automatic` fallback, used only
  when the bytecode compiler rejects a construct. It is not selected per call.
- `Baseline` is the bytecode VM and is always correct.
- `Optimized` means "offer the call to the `OptimizedBackend` through a cached
  `CompiledArtifact`". If lowering rejects the function, the rejection is
  cached and the function stays `Baseline`.

## Wiring

`JitEngine` is a cloneable shared handle holding the policy, per-function call
counts, the cache, and an optional backend. `Vm::set_jit_engine` attaches it,
and `Realm::set_jit_engine` attaches it to the realm's VM (shared with every
`ScriptEvaluator`). The VM offers a call to the engine in `Vm::call`, before it
creates a frame, only for functions with no captured bindings. Constructors
(`new`) and class constructors are never offered.

Without an engine, or when the engine declines, behavior is exactly the
existing VM path.

## Cache key and identity

`CodeKey` is the identity of the function's shared `Chunk` plus the engine
generation. The cache entry holds the chunk alive, so an address cannot be
reused for different code while the entry exists. Reusing one compiled `Chunk`
(for example executing it repeatedly) reuses its keys; recompiling the same
source yields new chunks and so new keys. The cache is bounded by
`TierPolicy::max_tracked_functions`; functions beyond it stay in the baseline.

## Invalidation

An artifact stops being usable when any of these happens:

- `JitEngine::invalidate(chunk)` retires one function (code identity change);
- `JitEngine::invalidate_all()` retires everything and starts a new generation
  (realm or global assumption change). `Realm::reset_script_state` calls it;
- something holding the artifact's `CodeValidity` (for example a
  `Guard::CodeValid`) invalidates it directly. The engine notices on the next
  call, counts it, and rebuilds.

Invalidation is permanent for that artifact object; running code must check
`validity` before starting or continuing. The first optimized subset reads no
globals and no properties, so global writes do not need to invalidate it. Any
future artifact that assumes realm state must register a `CodeValid` guard and
the realm must invalidate it when that state changes.

## Backend contract (`OptimizedBackend`)

- Declining before any observable effect is always allowed; the VM then runs
  the call from the start.
- Completing is final: the outcome is the call's `JsResult` and every effect
  already happened. The VM delivers errors to script handlers exactly as for a
  baseline call.
- The backend must charge the same steps and loop iterations as the VM and is
  told how many are available. If it reports more than remain, the VM raises
  the normal limit error, so limits cannot be bypassed.
- The call-depth limit is checked by the VM first; at the limit the VM runs the
  call itself and raises its usual error.
- Deoptimizing mid-call is allowed after observable effects, by returning
  `BackendOutcome::Deoptimized(DeoptExit)`. The exit carries a `SafePoint`
  (artifact `CodeKey` plus bytecode offset) and a `DeoptState` that describes
  only the frames the optimized call created: operands, lexical slots,
  handlers, and the budget left. See "Deoptimizing mid-call" below.
- Never turn a thrown value, host error, or limit error into a deoptimization.
  Those are `Completed` results (or are raised by the VM after resuming).

## Deoptimizing mid-call

When the backend returns `Deoptimized`, the VM (`Vm::resume_exit`, in
`vm/tier.rs`):

1. **Validates everything before touching its state.** `DeoptExit::validate_entry`
   runs `DeoptState::validate` and checks that the safe point's key is the
   artifact's, that its site exists, that the first frame runs the artifact's
   chunk in `Call` mode, that the first frame's scope shape and operand count
   match the site, and that its resume offset is the safe point (one frame) or
   the instruction after the call (several frames). The budget may not exceed
   what the VM offered and its call-depth limit must equal the VM's.
2. **Fails closed.** Any failure returns a `JsErrorCategory::Jit` error
   ("invalid deoptimization exit: ..."). That category is not catchable by
   scripts, no frame from the exit is ever entered, and the VM is unchanged.
   `JitStats::rejected_exits` counts these.
3. **Owns the call's identity.** The first frame's `this`, receiver-less flag,
   arguments, callee, and `new_target` are overwritten with the values of the
   call the VM actually made, so the backend cannot misreport them.
4. **Splices.** The running frame is suspended after the call, and the exit's
   frames, operands, and handlers are placed on top of it (stack bases and
   handler depths are rebased). Budgets become the exit's remainder. The run
   loop then continues at the innermost frame's resume offset, so the guarded
   instruction runs in the VM and completed work is not repeated.
5. **Checks depth.** If the exit's frames would exceed the call-depth limit,
   the VM raises its usual "Maximum call stack size exceeded" limit error.

### What a backend must do

- Report a safe point that precedes every effect the VM will still perform and
  follows every effect already performed (including calls it made itself).
- Materialize every operand, lexical slot (with uninitialized bindings), and
  handler. Handler `frame_depth` and `stack_height` are relative to the exit's
  own frames and stack.
- Report the remaining budget exactly: the offered steps minus one per bytecode
  instruction already executed (including the call instruction of any callee it
  entered), the loop iterations left, and the VM's call-depth limit
  (`CallRequest::call_depth_limit`). If it cannot afford the work it already
  did, it must decline before any effect instead.
- Not rely on the exit being resumed: a rejected exit ends the call with a
  `Jit` error, and effects the backend performed stay performed.

## Top-level loops

Hot loops at the top level of a script enter the backend through
`OptimizedBackend::enter_loop` (on-stack replacement). The policy, entry
contract, rejections, and invalidation are in [jit-osr.md](jit-osr.md).

## Current limitations

- The production backend is the portable image in `jit::native`, selected
  explicitly (see [jit-native-backend.md](jit-native-backend.md)). Engines
  configured without a backend still profile and compile but always run
  baseline. Tests also use small IR-executing backends to prove the integration.
- Lowering rejects most functions today (globals, properties, closures), so
  they are cached as `Rejected` and run in the VM.
- Mid-call deoptimization is wired for plain bytecode calls
  (`Instruction::Call` and its method forms). Constructor calls (`new`,
  `super(...)`) are not offered to the backend. The wiring is proven with a
  test-only backend (`tests/jit_deopt_resume.rs`); the production native backend
  declines instead, since its subset has no effects to resume after.
- Iterators cannot be represented in an exit, so a safe point may not be inside
  an iteration.
