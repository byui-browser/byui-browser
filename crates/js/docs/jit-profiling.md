# JIT execution profiling and tier-up thresholds

This document describes the deterministic profiler that decides which
functions are hot (issue #495). It extends `jit-vm-integration.md`; the types
live in `crates/js/src/jit` (`TierPolicy`, `JitEngine`, `FunctionCounters`).

## What is counted

Two counters per function body, nothing else:

- **calls**: one per bytecode call of the function;
- **loop iterations**: one per backward jump taken while a frame of the
  function runs, summed over all calls. This is the same event the VM already
  charges against `loop_iteration_limit`.

Counters never use a clock, so a program produces the same counts and the same
tier-up requests on every run and machine.

Function counters cover function bodies only. A top-level script is not a
function body and its chunk is rebuilt on every execution, so its loops are
counted separately, per execution, for on-stack replacement; see
[jit-osr.md](jit-osr.md).

## Identity

Counters belong to the function's shared `Chunk` (the same identity as
`CodeKey`, see `jit-vm-integration.md`). A loop in a callee is charged to the
callee, not the caller. Executing the same compiled `Chunk` again keeps
accumulating; recompiling source starts new counters.

## Configuration and defaults

Thresholds live in `TierPolicy`, passed to `JitEngine::new`/`with_backend`, or
set on a realm with `Realm::set_jit_policy`.

| field                           | default | meaning                                              |
| ------------------------------- | ------- | ---------------------------------------------------- |
| `profiling`                     | `true`  | count and compile; `false` makes the engine inert    |
| `promote_after_calls`           | `50`    | hot after this many calls; `0` disables the trigger  |
| `promote_after_loop_iterations` | `1000`  | hot after this many backward jumps; `0` disables it  |
| `max_tracked_functions`         | `4096`  | bound on tracked functions                           |
| `max_pending_requests`          | `64`    | bound on undrained tier-up requests                  |
| `promote_after_toplevel_loop_iterations` | `1000` | OSR attempt after this many backward jumps of one top-level loop in one execution; `0` disables it |
| `max_tracked_loops`             | `256`   | bound on counted and recorded top-level loops        |

A function is hot when either enabled trigger is reached.
`TierPolicy::disabled()` turns everything off.

## Tier-up requests

When a counter first reaches its threshold, the engine queues one
`TierUpRequest` (function key, name, `HotCall` or `HotLoop`, count). Tests and
hosts read them with `JitEngine::take_tier_up_requests`, which drains the
queue oldest first. A request fires exactly once per counter. A hot loop does
not switch tiers mid-run (there is no on-stack replacement); the function is
compiled on its next call.

## Bounds

- Each counter stops at its threshold, so it cannot grow without bound and
  needs no separate cap. Under concurrent callers a counter may overshoot by at
  most the number of threads.
- At most `max_tracked_functions` functions are tracked; others stay in the
  baseline tier.
- At most `max_pending_requests` requests wait; later ones are dropped and
  counted in `JitStats::dropped_requests`.

## Overhead

- **No engine attached**: one `None` check per call and per backward jump.
- **Engine with `profiling: false`**: one extra check per call; no counters,
  no lock, no allocation.
- **Profiling on**: one lock and map lookup per call (shared with the cache
  lookup), and one relaxed atomic compare per backward jump until the loop
  threshold is reached; afterwards the jump costs a single relaxed load.

The `overhead_report` test (ignored by default) prints timings for the three
cases:
`cargo test -p js --release --test jit_profiling overhead -- --ignored --nocapture`.
Timing is machine-dependent, so nothing asserts on it.

## Semantics

Profiling only increments counters and may queue a request. It never changes a
result, an error, the order of effects, or any budget: tests compare results
and every execution limit (steps at the exact boundary, loop iterations, call
depth) with and without profiling.

## Limitations

- On-stack replacement exists only for top-level loops (see
  [jit-osr.md](jit-osr.md)); a hot loop inside a function still waits for the
  function's next call.
- Counters restart when an engine is replaced (`Realm::set_jit_policy`) or an
  entry is invalidated.
- Deoptimization counters (to back off from a function that keeps failing
  guards) are a follow-up.
