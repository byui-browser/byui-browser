//! Baseline JIT intermediate representation and bytecode-to-IR lowering.
//!
//! This module implements the IR contract from `docs/jit-architecture.md`
//! (issue #492). It is deliberately **not** a code generator: nothing here
//! emits, allocates, or runs native code, and nothing here executes
//! JavaScript. The pipeline is
//!
//! ```text
//! bytecode::Chunk --lower_chunk--> IrFunction --verify--> (future backend)
//!        \
//!         \-- unsupported / malformed -> LowerError -> keep running on the Vm
//! ```
//!
//! # Contract
//!
//! - [`lower_chunk`] only reads a [`Chunk`](crate::bytecode::Chunk). It never
//!   mutates it, so a failed lowering leaves the chunk exactly as the VM
//!   expects it and the caller simply keeps executing in the VM. Lowering
//!   never panics on hostile bytecode.
//! - Every instruction outside the supported subset is reported as
//!   [`LowerError::Unsupported`] with its offset. Lowering is all-or-nothing:
//!   there is no partially lowered function and no silent approximation.
//! - Lowering only visits instructions reachable from offset 0, so dead code
//!   the compiler leaves after a `return` does not block a function.
//! - Every [`IrFunction`] returned by lowering has passed
//!   [`IrFunction::verify`].
//!
//! # Supported subset
//!
//! Function bodies built from: `undefined`/`null`/boolean/number constants,
//! parameters (`LoadArgument`), lexical locals (`EnterScope`, `ExitScope`,
//! `DeclareLocal`, `InitializeLocal`, `LoadLocal`, `StoreLocal`), unary and
//! binary operators (arithmetic, bitwise, shifts, comparisons, equality),
//! `Jump`/`JumpIfFalse`/`JumpIfTrue` branches (which cover `if`, loops,
//! `&&`, `||`, and `?:`), calls through the VM (`Call`), the stack shuffles
//! `Pop`/`Swap`/`Dup`/`Dup2`/`MoveTop`, and `Return`.
//!
//! Everything else is a fallback, including globals, captures, strings and
//! other heap constants, property access, `this`, closures and classes,
//! exceptions, iterators, `in`/`instanceof`, and assignment to a `const`
//! binding. Each such decision is explicit and tested; widening the subset
//! is a later change.
//!
//! # Guards, deoptimization, and VM fallback
//!
//! Optimized code may rely only on facts checked by a [`Guard`]. On failure
//! the VM continues, via [`Vm::resume`](crate::Vm::resume), from a safe point
//! described by a [`DeoptState`], and runs the guarded instruction itself, so
//! no error or side effect is lost or repeated. Guards never run user or host
//! code. Limit errors are never turned into fallback. The full boundary is
//! documented in `crates/js/docs/jit-deopt-fallback.md`.
//!
//! # What IR operations mean
//!
//! IR operations are *generic*: [`IrOp::Binary`] has the exact semantics of
//! the VM's binary operator, including coercion and errors. Backends must
//! not assume numbers without a guard (issue #493). Operations that may
//! throw or run user code ([`IrOp::Unary`], [`IrOp::Binary`], [`IrOp::Call`])
//! stay in program order; lowering never reorders or removes them.

mod deopt;
mod engine;
mod guard;
mod ir;
mod lower;
pub mod native;
mod osr;
mod profile;
mod select;

pub use deopt::{
    DeoptError, DeoptExit, DeoptReason, DeoptSite, DeoptState, FrameContext, FrameState,
    HandlerState, MaterializedFrame, RemainingBudget, ReturnKind, SafePoint, SlotState,
};
pub use engine::{
    ArtifactState, BackendOutcome, BackendSlot, CallPlan, CallRequest, CodeKey, CompiledArtifact,
    ExecutionTier, JitEngine, JitStats, OptimizedBackend, TierDecision, TierInput, TierPolicy,
};
pub use guard::{
    CodeValidity, Guard, GuardFailure, GuardFailureReason, GuardPoint, PropertyAssumption,
    RuntimeEnv, ValueKind, check_guards,
};
pub use ir::{
    BlockId, Constant, Edge, IrBlock, IrBuilder, IrFunction, IrInst, IrLocal, IrOp, LocalId,
    Terminator, ValueId, VerifyError,
};
pub use lower::{LowerError, MalformedReason, lower_chunk, lower_function};
pub use native::{
    BackendError, Budget, Charge, CodeMemory, Exit, ExitReason, MAX_CODE_BYTES, MemoryState,
    NativeBackend, NativeCode, NativeStats, TargetArch,
};
pub(crate) use osr::OsrSession;
pub use osr::{LoopKey, LoopRecord, OsrArtifact, OsrEntry, OsrOutcome, OsrRejection, ScriptId};
pub use profile::{FunctionCounters, ProfileSnapshot, TierUpReason, TierUpRequest};
pub use select::{BACKEND_ENV, BackendReport, BackendRequest, Unavailable, select_backend};
