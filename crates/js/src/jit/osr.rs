//! On-stack replacement (OSR) for hot top-level loops.
//!
//! Function-entry compilation (see [`FunctionCounters`](super::FunctionCounters))
//! cannot help a loop that runs at the top level of a script: the script is
//! entered once and compiled again for every execution. This module defines
//! the pieces that let a hot top-level loop move into optimized code at a
//! loop safe point instead of waiting for a call that never comes.
//!
//! # Identity and lifetime
//!
//! A top-level loop is named by a [`LoopKey`]: the [`ScriptId`] of the script
//! (a deterministic fingerprint of its bytecode, so the same source gets the
//! same id in every execution) plus the bytecode offset of the loop header,
//! which is the target of the loop's backward `Jump`.
//!
//! - **Counters** live in the VM for exactly one execution and are dropped
//!   with it. They hold the offset and a count, never the chunk.
//! - **Artifacts** ([`OsrArtifact`]) are lowered lazily, at most once per
//!   execution, and dropped when the execution ends. The engine never
//!   retains a script's chunk or IR across executions.
//! - **The engine's loop table** keeps only small [`LoopRecord`]s (a key,
//!   counts, and a structured [`OsrRejection`]) so a rejection is learned
//!   once per script rather than once per execution. It is bounded by
//!   [`TierPolicy::max_tracked_loops`](super::TierPolicy::max_tracked_loops).
//!
//! A fingerprint collision between two different scripts can only make the
//! engine skip an optimization (it reuses a recorded rejection); it can never
//! change what a script computes, because an entry is always built from the
//! running frame and checked against the lowered code of that same chunk.
//!
//! # The entry contract
//!
//! When a loop's backward-jump counter reaches
//! [`TierPolicy::promote_after_toplevel_loop_iterations`](super::TierPolicy::promote_after_toplevel_loop_iterations),
//! the VM attempts exactly one entry per loop per execution. The safe point
//! is the moment after the backward `Jump` was charged and before the
//! instruction at the header runs. The VM describes everything the optimized
//! code needs in an [`OsrEntry`], which is a [`DeoptState`] with one frame:
//!
//! - **operand stack**: `state.stack`, matching the stack of the lowered
//!   function's [`DeoptSite`](super::DeoptSite) at the header;
//! - **locals**: `state.frames[0].scopes`, matching the site's scopes;
//! - **handlers**: `state.handlers`, outermost first. The backend must either
//!   honour them (deliver a thrown value to `target` by returning a
//!   [`OsrOutcome::Deopt`] state positioned at the handler) or decline;
//! - **captures**: a top-level frame has none. The VM refuses entry with
//!   [`OsrRejection::CapturedEnvironment`] if it does, and with
//!   [`OsrRejection::SharedBinding`] if a closure shares one of the frame's
//!   bindings, because copying the value would break aliasing;
//! - **remaining execution limits**: `state.budget`. A backend may spend at
//!   most `steps` and `loop_iterations`, charged exactly as the VM charges
//!   (one step per bytecode instruction, one iteration per backward `Jump`).
//!
//! The backend answers with an [`OsrOutcome`]:
//!
//! - [`OsrOutcome::Declined`] before any effect: the VM keeps running the
//!   loop and the engine records [`OsrRejection::BackendDeclined`].
//! - [`OsrOutcome::Completed`]: the program finished in optimized code. The
//!   result is the script's completion value or the error it ends with; the
//!   VM charges the reported work and clears its handlers (the backend has
//!   already consumed them), so the error is not delivered a second time.
//! - [`OsrOutcome::Deopt`]: execution left optimized code at a safe point.
//!   The VM validates the state, installs it, and continues in the VM at
//!   `resume_offset`. This is how limits, errors, and unsupported operations
//!   reach the VM unchanged: the VM executes the instruction itself.
//!
//! # Unsupported loops
//!
//! A loop that cannot be entered is never an error. The engine records a
//! structured [`OsrRejection`] for its key and execution continues in the VM
//! with identical semantics. See `docs/jit-osr.md` for the full list.

use super::deopt::DeoptState;
use super::guard::CodeValidity;
use super::ir::IrFunction;
use super::lower::LowerError;
use crate::bytecode::{Chunk, Instruction};
use crate::{JsResult, Value};
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::fmt::{self, Write as _};
use std::hash::Hasher;
use std::sync::Arc;

/// A deterministic fingerprint of a script's top-level bytecode.
///
/// Equal scripts have equal ids in every execution and on every machine.
/// Different scripts almost always differ, but the id is only used to share
/// profiling knowledge, so a collision can at worst suppress an optimization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ScriptId(pub u64);

impl ScriptId {
    /// Fingerprints `chunk`'s instructions, names, and primitive constants.
    ///
    /// The compiler assigns binding slots, and orders the declarations that
    /// open a scope, by iterating a hash map, so two compilations of the same
    /// source can number slots and order declarations differently. The
    /// fingerprint therefore ignores slot numbers, resolves each name index
    /// to its text, and treats a run of consecutive declarations as a set.
    /// Everything else (opcodes, jump targets, scope depths, constants) is
    /// hashed in order.
    pub fn of(chunk: &Chunk) -> Self {
        struct Sink(DefaultHasher);
        impl fmt::Write for Sink {
            fn write_str(&mut self, text: &str) -> fmt::Result {
                self.0.write(text.as_bytes());
                Ok(())
            }
        }
        fn hash_text(text: &str) -> u64 {
            let mut hasher = DefaultHasher::new();
            hasher.write(text.as_bytes());
            hasher.finish()
        }
        let mut sink = Sink(DefaultHasher::new());
        // Writing into the hasher cannot fail.
        let mut declarations: u64 = 0;
        let mut in_run = false;
        for instruction in &chunk.code {
            let text = canonical(instruction, &chunk.names);
            if text.starts_with("Declare") {
                declarations = declarations.wrapping_add(hash_text(&text));
                in_run = true;
                continue;
            }
            if in_run {
                let _ = write!(sink, "|D{declarations}");
                declarations = 0;
                in_run = false;
            }
            let _ = write!(sink, "|{text}");
        }
        if in_run {
            let _ = write!(sink, "|D{declarations}");
        }
        for constant in &chunk.constants {
            let _ = match constant {
                Value::Undefined | Value::Null | Value::Boolean(_) | Value::String(_) => {
                    write!(sink, "|{constant:?}")
                }
                Value::Number(n) => write!(sink, "|n{}", n.to_bits()),
                _ => write!(sink, "|?"),
            };
        }
        let _ = write!(sink, "|{}", chunk.functions.len());
        Self(sink.0.finish())
    }
}

/// An instruction's debug text without slot numbers and with name indices
/// replaced by the names.
fn canonical(instruction: &Instruction, names: &[String]) -> String {
    let mut text = format!("{instruction:?}");
    for (field, resolve) in [("slot: ", false), ("name: ", true)] {
        while let Some(start) = text.find(field) {
            let digits = text[start + field.len()..]
                .chars()
                .take_while(char::is_ascii_digit)
                .count();
            let end = start + field.len() + digits;
            let replacement = if resolve {
                let index: usize = text[start + field.len()..end].parse().unwrap_or(usize::MAX);
                format!("name={:?}", names.get(index))
            } else {
                String::new()
            };
            text.replace_range(start..end, &replacement);
        }
    }
    text
}

/// The stable identity of one top-level loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LoopKey {
    /// The script the loop belongs to.
    pub script: ScriptId,
    /// Bytecode offset of the loop header: the target of its backward jump,
    /// and the instruction the VM executes first after entering optimized
    /// code.
    pub header: usize,
}

/// Why a loop was not entered in optimized code.
///
/// Every variant is expected, not an error in the program. The loop simply
/// keeps running in the VM, and the engine remembers the reason for the loop's
/// [`LoopKey`] (see [`JitEngine::osr_rejection`](super::JitEngine::osr_rejection)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OsrRejection {
    /// No [`OptimizedBackend`](super::OptimizedBackend) is attached.
    NoBackend,
    /// The script (not just the loop) uses bytecode outside the lowering
    /// subset, such as global bindings, closures, or `try`. Lowering is
    /// all-or-nothing, so one unsupported instruction rejects every loop in
    /// the script.
    Lowering(LowerError),
    /// The loop header is not a reachable safe point of the lowered code, or
    /// the lowered code's stack and scopes disagree with the running frame.
    NoSafePoint,
    /// An iteration (`for-in`/`for-of`) is active in the frame. Iterator
    /// state is not representable in an entry.
    ActiveIterator,
    /// The frame has captured environments.
    CapturedEnvironment,
    /// A closure shares a binding of the frame, so its value cannot be
    /// copied into optimized code without breaking aliasing.
    SharedBinding {
        /// Index of the scope, outermost first.
        scope: usize,
        /// Slot within the scope.
        slot: usize,
    },
    /// The backend returned [`OsrOutcome::Declined`].
    BackendDeclined,
}

impl fmt::Display for OsrRejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoBackend => write!(f, "no optimizing backend is attached"),
            Self::Lowering(error) => write!(f, "script cannot be lowered: {error}"),
            Self::NoSafePoint => write!(f, "loop header is not a usable safe point"),
            Self::ActiveIterator => write!(f, "an iteration is active in the frame"),
            Self::CapturedEnvironment => write!(f, "the frame has captured environments"),
            Self::SharedBinding { scope, slot } => {
                write!(
                    f,
                    "binding {slot} of scope {scope} is shared with a closure"
                )
            }
            Self::BackendDeclined => write!(f, "the backend declined the entry"),
        }
    }
}

/// What the engine remembers about one top-level loop between executions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopRecord {
    /// The loop.
    pub key: LoopKey,
    /// Times the backend took over this loop.
    pub entries: u64,
    /// Times execution came back to the VM from optimized code.
    pub deopts: u64,
    /// Why the loop cannot be entered, if known. A rejected loop is not
    /// attempted again until the engine is invalidated.
    pub rejection: Option<OsrRejection>,
}

/// A script lowered for loop entry. Exists for one execution only.
#[derive(Debug)]
pub struct OsrArtifact {
    /// The script this was built from.
    pub script: ScriptId,
    /// The lowered, verified IR of the whole top-level chunk, including a
    /// safe point at every reachable offset.
    pub ir: IrFunction,
    /// Cleared when the engine is invalidated. A backend must not start or
    /// continue optimized execution once it is invalid.
    pub validity: CodeValidity,
    /// The chunk the IR was lowered from.
    pub chunk: Arc<Chunk>,
}

/// The interpreter state handed to a backend at a loop safe point.
///
/// See `docs/jit-osr.md` for what each part means.
#[derive(Debug, Clone)]
pub struct OsrEntry {
    /// The loop being entered.
    pub key: LoopKey,
    /// The VM's state: one frame resuming at `key.header`, the operand stack,
    /// active handlers, and the remaining budget.
    pub state: DeoptState,
}

/// What a backend did with an [`OsrEntry`].
#[derive(Debug)]
pub enum OsrOutcome {
    /// Not entered, with no observable effect.
    Declined,
    /// The rest of the program ran in optimized code.
    Completed {
        /// The script's completion value, or the error it ended with.
        result: JsResult<Value>,
        /// Steps charged, as the VM would have charged them.
        steps: u64,
        /// Loop iterations charged, as the VM would have charged them.
        loop_iterations: u64,
    },
    /// Execution left optimized code at a safe point; the VM continues from
    /// this state. Its [`DeoptState::budget`] must not exceed the entry's.
    Deopt(DeoptState),
}

/// The VM's per-execution loop accounting. Dropped with the execution.
#[derive(Debug)]
pub(crate) struct OsrSession {
    threshold: u64,
    max_loops: usize,
    counters: HashMap<usize, u64>,
    /// The chunk being run, held only for this execution.
    pub(crate) chunk: Arc<Chunk>,
    pub(crate) validity: CodeValidity,
    pub(crate) script: Option<ScriptId>,
    pub(crate) artifact: Option<Result<Arc<OsrArtifact>, OsrRejection>>,
    pub(crate) untracked: u64,
}

impl OsrSession {
    pub(crate) fn new(
        threshold: u64,
        max_loops: usize,
        chunk: Arc<Chunk>,
        validity: CodeValidity,
    ) -> Self {
        Self {
            threshold,
            max_loops,
            counters: HashMap::new(),
            chunk,
            validity,
            script: None,
            artifact: None,
            untracked: 0,
        }
    }

    /// Counts one backward jump to `header`. Returns true exactly once per
    /// loop: on the iteration that reaches the threshold. Counters stop at
    /// the threshold, so memory is bounded by `max_loops` entries.
    pub(crate) fn on_back_edge(&mut self, header: usize) -> bool {
        if self.counters.len() >= self.max_loops && !self.counters.contains_key(&header) {
            self.untracked += 1;
            return false;
        }
        let count = self.counters.entry(header).or_insert(0);
        if *count >= self.threshold {
            return false;
        }
        *count += 1;
        *count == self.threshold
    }

    /// The script's id, computed on first use.
    pub(crate) fn script(&mut self) -> ScriptId {
        *self.script.get_or_insert_with(|| ScriptId::of(&self.chunk))
    }
}
