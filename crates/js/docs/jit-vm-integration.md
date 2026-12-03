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

## Top-level loops

Hot loops at the top level of a script enter the backend through
`OptimizedBackend::enter_loop` (on-stack replacement). The policy, entry
contract, rejections, and invalidation are in [jit-osr.md](jit-osr.md).

## Current limitations

- No native backend exists yet. Tests use a small IR-executing backend to prove
  the integration; production engines configured without a backend profile and
  compile but always run baseline.
- Lowering rejects most functions today (globals, properties, closures), so
  they are cached as `Rejected` and run in the VM.
- Guard-failure deoptimization from a running backend into `Vm::resume` is not
  yet wired into `Vm::call`; backends currently decline instead of resuming
  mid-call.
