# On-stack replacement of hot top-level loops

Function-entry compilation cannot help a loop at the top level of a script:
the script is entered once, and its chunk is rebuilt for every execution. OSR
lets such a loop move into optimized code at a loop safe point instead of
waiting for a call that never comes. The code is in `jit/osr.rs`,
`jit/engine.rs`, and `vm/osr.rs`. Tests are in `tests/jit_osr.rs`.

Out of scope: closures, iterators, async, and dynamic code are not widened by
this work. OSR inside a function body is also not provided.

## Policy

Counting is deterministic: it uses the VM's own backward-jump unit, never a
clock.

| `TierPolicy` field                       | default | meaning                                               |
| ---------------------------------------- | ------- | ----------------------------------------------------- |
| `promote_after_toplevel_loop_iterations` | `1000`  | backward jumps of one loop, in one execution, before an entry is attempted; `0` disables OSR |
| `max_tracked_loops`                      | `256`   | loops counted per execution, and `LoopRecord`s kept   |

- A counter exists per loop header (the target of the backward `Jump`) and per
  execution. It stops at the threshold, so an entry is attempted at most once
  per loop per execution, on exactly the threshold-th backward jump.
- Only the top-level frame is profiled. A loop in a called function is not
  counted here.
- Loops beyond `max_tracked_loops` in one execution are not counted
  (`JitStats::osr_untracked_back_edges`). The engine also stops creating
  `LoopRecord`s at the bound.
- `profiling: false` or a threshold of `0` costs one `None` check per backward
  jump and records nothing.

## Identity and lifetime

A loop is a `LoopKey { script: ScriptId, header: usize }`.

- `ScriptId` fingerprints the top-level bytecode: opcodes, jump targets, scope
  depths, name text, and primitive constants. The compiler numbers slots and
  orders the declarations opening a scope by iterating a hash map, so two
  compilations of one source can differ there; the fingerprint ignores slot
  numbers and treats a run of declarations as a set, so it is the same for
  every execution of the same source. A collision can only make the engine
  reuse a recorded rejection and skip an optimization. It cannot change a
  result, because an entry is always built from the running frame and checked
  against lowered code of that same chunk.
- Counters live in the VM for one execution and hold only offsets and counts.
- The lowered `OsrArtifact` (IR plus the chunk) is built lazily, once per
  execution, and dropped when the execution ends. The engine never keeps a
  script's chunk or IR across executions.
- The engine keeps small `LoopRecord`s (key, entry and deopt counts,
  `OsrRejection`) so a rejection is learned once per script, not once per
  execution. Read them with `loop_record`, `loop_records`, `osr_rejection`.

## The entry contract

When a loop becomes hot the VM builds an `OsrEntry`, a `DeoptState` with one
frame resuming at the loop header. The safe point is the moment after the
backward `Jump` was charged and before the header instruction runs.

| part            | where                       | rule                                                                 |
| --------------- | --------------------------- | -------------------------------------------------------------------- |
| operand stack   | `state.stack`               | matches the `DeoptSite` stack of the lowered header                  |
| locals          | `state.frames[0].scopes`    | matches the site's scopes; `None` value is an uninitialized binding  |
| handlers        | `state.handlers`            | honour them (leave at the handler's safe point) or decline           |
| captures        | none                        | entry is refused if the frame has captures or a closure shares a binding |
| remaining limits| `state.budget`              | spend at most `steps` and `loop_iterations`, charged as the VM does  |

`OptimizedBackend::enter_loop` (default: decline) answers with an `OsrOutcome`:

- `Declined`: free of effects; the loop continues in the VM and the engine
  records `OsrRejection::BackendDeclined`.
- `Completed { result, steps, loop_iterations }`: the program finished. The VM
  charges the work (overdrawing the budget is a normal limit error), clears
  its handlers and stack, and returns the result, so the error is not
  delivered a second time.
- `Deopt(state)`: execution left optimized code at a safe point. The VM
  validates the state (it must pass `DeoptState::validate`, run the same
  chunk, and not exceed the entry's budget; otherwise a runtime error
  "invalid OSR exit"), installs it, and runs the instruction at the resume
  offset itself. Errors, limits, and unsupported operations therefore surface
  from the VM exactly as in a VM-only run. Limit errors are never turned into
  fallback.

## Unsupported loops

Anything unsupported is a structured `OsrRejection` for the loop's key; the
VM continues with unchanged semantics and the loop is not retried until the
engine is invalidated.

| rejection                       | cause                                                              |
| ------------------------------- | ------------------------------------------------------------------ |
| `NoBackend`                     | the engine has no backend                                          |
| `Lowering(LowerError)`          | the script uses bytecode outside the lowering subset (global `var`/`let`/`function`, strings, properties, closures, `try`, ...). Lowering is all-or-nothing, so this rejects every loop in the script |
| `NoSafePoint`                   | the header is not a lowered safe point, or its shape disagrees with the frame |
| `ActiveIterator`                | a `for-in`/`for-of` is active in the frame                         |
| `CapturedEnvironment`           | the frame has captured environments                                |
| `SharedBinding { scope, slot }` | a closure shares a binding of the frame                            |
| `BackendDeclined`               | the backend declined                                               |

In practice, today's lowering means scripts that keep their state in
block-scoped `let`/`const` and use numeric operations qualify; scripts that
use global bindings (every plain top-level `var`/`let`) are rejected with
`Lowering`. Widening the lowering subset widens OSR with no change here.

## Invalidation

`JitEngine::invalidate_all` (called by `Realm::reset_script_state`) clears all
`LoopRecord`s, so rejections are forgotten and loops are retried, and marks
the generation's `OsrArtifact::validity` invalid, so a backend must refuse to
start or continue optimized loop code for an execution in flight. The VM skips
the attempt if the flag is already invalid when a loop becomes hot, and does
not record that as a rejection. Function-level `invalidate(chunk)` does not
affect top-level loops, which are not tied to a cached chunk.

## Benchmark

`osr_benchmark` in `tests/jit_osr.rs` is `#[ignore]`d:

```text
cargo test --release -p js --test jit_osr -- --ignored --nocapture osr_benchmark
```

It prints the cost of one transition (a 12-iteration loop that crosses a
threshold of 10, repeated) and the per-iteration cost of a 2,000,000-iteration
loop in the VM versus after OSR. The backend in the test is an IR evaluator
over numbers, not native code. One local release run (Windows, unoptimized
test backend allocations included) gave about 299 ns/iteration in the VM,
about 101 ns/iteration after OSR (2.97x), and about 18 us per transition,
which is dominated by lowering the script. Treat the numbers as indicative.
