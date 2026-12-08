# ADR 0001: JIT native code backend and dependencies

- **Status**: Proposed
- **Date**: 2026-12-03
- **Deciders**: JavaScript Engine Team, plus the three-engineer review the ADR process requires (pending)

## Context

Issue #496 asks for a memory-safe backend that turns the baseline IR into
executable code. `crates/js` is `#![forbid(unsafe_code)]`, and
`crates/js/docs/jit-architecture.md` requires that any executable-memory or
code-generation dependency be reviewed for platform, licensing, and failure
behavior *before* it is enabled. Real machine code needs `unsafe` (mapping
pages, changing their protection, calling into them) somewhere.

## Decision

1. **Add no dependency now.** `jit::native` ships a portable code image run
   by safe Rust, behind the `CodeMemory` lifecycle (writable, executable,
   released) and the `NativeBackend` API. x86-64 and AArch64 return
   `BackendError::UnsupportedTarget` and the VM keeps running the function.
2. **Machine-code targets, when added, go in a separate, small crate** that
   owns all `unsafe` (page mapping and protection, instruction-cache
   flushing), so `crates/js` stays `forbid(unsafe_code)`. Per the PR rules,
   that crate needs two experienced reviewers and Miri.
3. Any code-generation dependency must be on the `deny.toml` license
   allow-list and pass `cargo deny` in CI.

## Candidates (not adopted)

| Candidate | License | Notes |
|-----------|---------|-------|
| `cranelift-codegen` / `cranelift-jit` | Apache-2.0 WITH LLVM-exception (allowed by `deny.toml`) | Full optimizing backend with its own IR; many transitive crates and `unsafe`; large compile-time cost. Better fit once the IR needs real optimization. |
| `dynasmrt` | MPL-2.0 (**not** on the allow-list) | Assembler, not a compiler; we would hand-write each instruction sequence. Needs a license decision first. |
| `memmap2` / `region` for pages only | MIT OR Apache-2.0 | Covers mapping and protection but not emission; we would still write the encoder. |
| Hand-written encoder + `VirtualAlloc`/`mmap` | n/a | No dependency, but we own every `unsafe` line and per-OS code. |

## Consequences

- The IR-to-image path, W^X lifecycle, invalidation, calling convention, and
  fallback behavior are in place and tested without `unsafe`.
- The portable image is now connected to production execution through
  `OptimizedBackend` (exact step and loop charging, code owned by the
  artifact; see `crates/js/docs/jit-native-backend.md`). It runs at about VM
  speed, so there is no speedup until a machine-code adapter exists.
- Choosing among the candidates above is still open and needs this ADR
  approved.
