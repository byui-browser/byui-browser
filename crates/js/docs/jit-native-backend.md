# Native backend in the production runtime

How the memory-safe native backend (`jit::native`) is selected, what it runs,
how it stays safe, and how to find out why a function is not running natively.
It builds on `jit-architecture.md` and `jit-vm-integration.md`; the decision
record for dependencies is `docs/adr/0001-jit-native-backend.md`.

## What "native" means today

`crates/js` is `#![forbid(unsafe_code)]`. The only target that can execute is
`TargetArch::Portable`: a compact register-slot image, emitted into
`CodeMemory` (write-xor-execute enforced) and run by safe Rust. It is real
compiled code in the sense that matters for the runtime contract (compile once
per function, cache, invalidate, scrub, charge exactly) but it is **not CPU
machine code**. `TargetArch::X86_64` and `TargetArch::Aarch64` exist so a
deployment can *ask* for machine code and be told it is unavailable
(`BackendError::UnsupportedTarget`) instead of silently getting something
else. A machine-code adapter needs `unsafe` (mapping and calling pages) and
belongs in a separate, reviewed crate (ADR 0001).

Measured on the benchmark below, the portable image is about VM speed
(0.8x–1.1x of the baseline), so enabling it is a correctness-and-plumbing
milestone, not a speedup.

## Selecting the backend

Nothing runs optimized code unless asked. The default is the baseline VM.

| How                                              | Effect                                              |
| ------------------------------------------------ | --------------------------------------------------- |
| `Realm::set_jit_backend(BackendRequest)`         | Selects for one realm; returns a `BackendReport`.   |
| `JitEngine::with_requested_backend(policy, req)` | Same, for an engine you manage.                     |
| `select_backend(req)`                            | Just resolve a request.                             |
| `BYUI_JS_BACKEND` environment variable           | Read by `BackendRequest::from_env()`; the browser reads it when it creates a document's realm. |

`BackendRequest`:

- `Disabled` (default; `off`): run the VM. A realm with no engine stays that
  way.
- `Auto` (`auto`): the best supported target on this host. Today that is
  `Portable`.
- `Target(t)` (`portable`, `x86_64`, `aarch64`): exactly that target or the VM,
  with the reason reported.

An unrecognized `BYUI_JS_BACKEND` value is logged and treated as `Disabled`, so
a typo can never switch optimization on. Selection never fails a realm.

## Build flags

| Feature          | Default | Effect                                                                  |
| ---------------- | ------- | ----------------------------------------------------------------------- |
| `native-backend` | on      | Allows `NativeBackend` to be created. Off: every selection reports `BackendError::FeatureDisabled` and all code runs in the VM. |

```text
cargo build -p js --no-default-features     # VM only
```

The feature adds no dependencies and no `unsafe`.

## Target support

| Target     | Status        | Notes                                                        |
| ---------- | ------------- | ------------------------------------------------------------ |
| `Portable` | supported     | Every host. Safe Rust.                                       |
| `X86_64`   | not available | `UnsupportedTarget`; needs a reviewed adapter crate.         |
| `Aarch64`  | not available | Same.                                                        |

## Dependencies and licensing

None added. `getrandom`, `fancy-regex`, `unicode-ident`, `log`, and `common`
are the crate's existing dependencies; the backend uses only `std`
(`std::sync`, atomics). The benchmark also uses only `std`. Any future
code-generation dependency must be on the `deny.toml` allow-list and pass
`cargo deny` (ADR 0001 lists candidates and their licenses).

## What runs natively

Supported: constants, arguments, locals, unary operators, binary operators
except `in` and `instanceof`, jumps, branches, returns, with primitive operands.

Everything else stays in the VM and is reported, not retried: calls
(`UnsupportedInstruction`), and anything lowering already rejects (globals,
properties, closures). An object, array, or function reaching an operator
exits compiled code first, because applying the operator could run user code.

## Contract with the VM

- **Ownership and lifetime.** The `NativeCode` is stored inside the
  `CompiledArtifact` (`artifact.backend_data`). It lives exactly as long as the
  artifact. When the engine drops it (invalidation, cache replacement, engine
  drop) the image is scrubbed and its bytes return to the memory budget. There
  is no side table that could outlive the function or be hit by an address
  reused for different code.
- **Memory transitions.** `CodeMemory` is `Writable` → `Executable` →
  `Released`; it is never both writable and executable, and released memory is
  never executable again. Allocation goes through `try_reserve`, so a host
  allocation failure is `BackendError::AllocationFailed`, not an abort.
  `NativeBackend::with_memory_budget` bounds the total code held at once
  (`OutOfCodeMemory`).
- **Invalidation.** The artifact's `CodeValidity` is shared with the code.
  Invalidating it stops new calls immediately; `NativeCode::invalidate` also
  waits for running calls before scrubbing.
- **Threads.** `NativeBackend` and `NativeCode` are `Send + Sync`; images are
  immutable once sealed; a read lock held for the whole call keeps the image
  alive while it runs.
- **Values.** Arguments are borrowed and cloned into frame slots; objects keep
  their identity (shared handles). `this` is not passed because supported IR
  never reads it.
- **Errors, thrown values, host callbacks.** Compiled code cannot raise, catch,
  or call out. Anything that could (an operator error, an uninitialized
  binding, a call) is declined before any observable work and the VM re-runs
  the call from the start and raises the identical error.
- **Limits.** Each block charges the VM's step count (one per bytecode
  instruction, including ones lowering folds away) and each backward `Jump`
  charges one loop iteration. If a call would charge more than the VM offered,
  it declines and the VM raises the limit error at the exact point baseline
  would. A separate image-instruction fuel bounds the work.
- **Deoptimization.** The supported subset has no side effects, so every exit
  is a restart: `BackendOutcome::Declined`. Mid-call frame reconstruction
  (`DeoptExit`) is not needed until effects are added.

## Diagnosing "why is it not native?"

1. **Was it selected?** Log `Realm::set_jit_backend(..).diagnosis()`, or run
   with `BYUI_JS_BACKEND=auto`. The report says which target is active or why
   none is (`not requested`, `unsupported code target X86_64`, `built without
   the native-backend cargo feature`).
2. **Is the function hot and eligible?** `JitEngine::stats()`: `compiled`
   counts lowered artifacts, `rejected` counts functions lowering refused
   (`JitEngine::rejection(chunk)` says why), `optimized_calls` counts native
   completions. Functions are promoted after `TierPolicy::promote_after_calls`
   (default 50).
3. **Did the backend accept it?** `NativeBackend::stats()`:
   `compile_failures` and `last_failure` (for example `UnsupportedInstruction
   at offset 9: calls cross the VM/host boundary`, `OutOfCodeMemory`),
   `deopted` (a call exited early and the VM ran it) and `declined`.
4. **Logs.** `RUST_LOG=js=debug` prints each function that stays in the VM and
   each early exit with its `ExitReason`.

## Benchmark

```text
cargo bench -p js --bench native_backend
```

Three separately reported sections: cold compilation (ns per compile and image
size), warm optimized execution (native vs VM, ns per call), and fallback
overhead (a function the backend declines, with and without an engine). It is
`std`-only. Compare sections on one machine. Indicative results on a
development laptop: compile 0.8–7 µs per function; warm call 0.81x–1.11x of
the VM; declining adds about 2% to a call that stays in the VM.

## Tests

`crates/js/tests/jit_native_runtime.rs`: selection and diagnosis, unsupported
target fallback, realm configuration, artifact lifetime and budget return,
repeated execution, thread safety and invalidation races, and native/VM
differential runs including exact step and loop limit boundaries.
`crates/js/tests/jit_native.rs` covers the backend in isolation.
