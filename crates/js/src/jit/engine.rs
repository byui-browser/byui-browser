//! Tier selection, the compiled-code cache, and invalidation.
//!
//! [`JitEngine`] is the one object the VM consults to decide how a bytecode
//! function runs. It owns the [`TierPolicy`], the per-function call profile,
//! the cache of lowered [`CompiledArtifact`]s, and the optional
//! [`OptimizedBackend`] that executes them. It is cheap to clone (a shared
//! handle), so a realm and its VMs can share one engine and one cache.
//!
//! See `docs/jit-vm-integration.md` for the policy table and the rules a
//! backend must follow.

use super::guard::CodeValidity;
use super::ir::IrFunction;
use super::lower::{LowerError, lower_function};
use crate::bytecode::{Chunk, FunctionTemplate};
use crate::{JsResult, Value};
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// How a function runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionTier {
    /// The tree-walk interpreter, used only when the bytecode compiler
    /// rejects a construct.
    Interpreter,
    /// The bytecode VM.
    Baseline,
    /// A cached [`CompiledArtifact`] run by the [`OptimizedBackend`], with
    /// the VM as the fallback.
    Optimized,
}

/// What the engine knows about a function's compiled code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactState {
    /// Nothing is cached for it.
    Missing,
    /// A valid artifact is cached.
    Valid,
    /// Lowering rejected it; the rejection is cached so it is not retried.
    Rejected,
}

/// The facts [`TierPolicy::select`] decides from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TierInput {
    /// Whether the bytecode compiler accepted the program.
    pub bytecode_available: bool,
    /// Calls observed so far, including the current one.
    pub calls: u64,
    /// What is cached.
    pub artifact: ArtifactState,
}

/// The outcome of [`TierPolicy::select`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TierDecision {
    /// The tier to run in.
    pub tier: ExecutionTier,
    /// Whether to try to build an artifact first. If building fails the
    /// function runs in [`ExecutionTier::Baseline`] and the failure is
    /// cached.
    pub compile: bool,
}

/// The single policy that picks a tier. Pure and deterministic: it uses call
/// counts, never time.
///
/// | bytecode compiled | cached artifact | calls               | decision                               |
/// |-------------------|-----------------|---------------------|----------------------------------------|
/// | no                | any             | any                 | `Interpreter`                          |
/// | yes               | `Valid`         | any                 | `Optimized`                            |
/// | yes               | `Rejected`      | any                 | `Baseline`                             |
/// | yes               | `Missing`       | `>= promote_after`  | `Optimized`, `compile = true`          |
/// | yes               | `Missing`       | `< promote_after`   | `Baseline`                             |
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TierPolicy {
    /// Calls after which a function is considered hot and compiled.
    pub promote_after_calls: u64,
    /// Most distinct functions the engine tracks. Further functions simply
    /// stay in the baseline tier, which bounds memory.
    pub max_tracked_functions: usize,
}

impl Default for TierPolicy {
    fn default() -> Self {
        Self {
            promote_after_calls: 50,
            max_tracked_functions: 4096,
        }
    }
}

impl TierPolicy {
    /// Applies the policy table above.
    pub fn select(&self, input: TierInput) -> TierDecision {
        let (tier, compile) = if !input.bytecode_available {
            (ExecutionTier::Interpreter, false)
        } else {
            match input.artifact {
                ArtifactState::Valid => (ExecutionTier::Optimized, false),
                ArtifactState::Rejected => (ExecutionTier::Baseline, false),
                ArtifactState::Missing if input.calls >= self.promote_after_calls => {
                    (ExecutionTier::Optimized, true)
                }
                ArtifactState::Missing => (ExecutionTier::Baseline, false),
            }
        };
        TierDecision { tier, compile }
    }
}

/// The stable identity of one compiled function body.
///
/// It is the identity of the function's shared [`Chunk`] plus the engine
/// generation that created it. The cache entry keeps the chunk alive, so the
/// identity cannot be reused for different code while the entry exists.
/// Recompiling the same source produces a different chunk, so it gets a new
/// key; reusing one compiled [`Chunk`] reuses its keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CodeKey {
    chunk_id: usize,
    generation: u64,
}

impl CodeKey {
    /// The engine generation this key belongs to.
    pub fn generation(&self) -> u64 {
        self.generation
    }
}

/// A function body lowered for optimized execution.
#[derive(Debug)]
pub struct CompiledArtifact {
    /// The cache key.
    pub key: CodeKey,
    /// The lowered, verified IR, including its safe points.
    pub ir: IrFunction,
    /// Cleared by invalidation. Code must not start or continue after it is
    /// invalid.
    pub validity: CodeValidity,
    /// The code this was built from. Held so the key stays unique.
    pub chunk: Arc<Chunk>,
}

/// What the VM tells a backend about a call.
#[derive(Debug)]
pub struct CallRequest<'a> {
    /// The receiver (`this`).
    pub receiver: &'a Value,
    /// The arguments as passed.
    pub arguments: &'a [Value],
    /// VM steps still available. A backend must not charge more.
    pub steps_available: u64,
    /// Backward jumps still available. A backend must not charge more.
    pub loop_iterations_available: u64,
}

/// What a backend did with a call.
#[derive(Debug)]
pub enum BackendOutcome {
    /// Not run, with no observable effect. The VM runs the call itself.
    Declined,
    /// Ran to completion.
    Completed {
        /// The return value or the error the VM would have produced.
        result: JsResult<Value>,
        /// Steps the VM would have charged for the same execution.
        steps: u64,
        /// Loop iterations the VM would have charged.
        loop_iterations: u64,
    },
}

/// Executes [`CompiledArtifact`]s.
///
/// # Contract
///
/// - **Declining is free.** Return [`BackendOutcome::Declined`] before any
///   observable effect (property write, host call, call into script). The VM
///   then runs the call from the start.
/// - **Completing is final.** A `Completed` outcome is the call's result:
///   its value or error, exactly as the VM would produce, and every effect
///   already performed. Errors are delivered to the caller's handlers by
///   the VM.
/// - **Charge exactly what the VM would.** `steps` and `loop_iterations`
///   must equal the VM's accounting. A backend that cannot guarantee that
///   within the available budget must decline.
/// - **Check validity.** Do not run an artifact whose
///   [`CompiledArtifact::validity`] is invalid.
pub trait OptimizedBackend: Send + Sync {
    /// Runs one call, or declines it.
    fn run(&self, artifact: &CompiledArtifact, request: &CallRequest<'_>) -> BackendOutcome;
}

/// Counters describing engine activity, for tests and diagnostics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JitStats {
    /// Artifacts built.
    pub compiled: u64,
    /// Functions lowering rejected.
    pub rejected: u64,
    /// Calls that found a valid artifact already cached.
    pub cache_hits: u64,
    /// Artifacts retired by invalidation.
    pub invalidations: u64,
    /// Calls a backend completed.
    pub optimized_calls: u64,
    /// Calls a backend declined.
    pub declined_calls: u64,
}

enum EntryState {
    Profiling,
    Compiled(Arc<CompiledArtifact>),
    Rejected(LowerError),
}

struct Entry {
    /// Keeps the chunk (and so the key) alive.
    _chunk: Arc<Chunk>,
    calls: u64,
    state: EntryState,
}

struct State {
    entries: HashMap<usize, Entry>,
    generation: u64,
    stats: JitStats,
}

struct Inner {
    policy: TierPolicy,
    backend: Option<Arc<dyn OptimizedBackend>>,
    state: Mutex<State>,
}

/// The shared tier-selection and code-cache handle. See the
/// module description above.
#[derive(Clone)]
pub struct JitEngine(Arc<Inner>);

impl fmt::Debug for JitEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JitEngine")
            .field("policy", &self.0.policy)
            .field("has_backend", &self.0.backend.is_some())
            .finish_non_exhaustive()
    }
}

impl JitEngine {
    /// Creates an engine with no backend: functions are profiled and
    /// compiled, but always run in the baseline VM.
    pub fn new(policy: TierPolicy) -> Self {
        Self::build(policy, None)
    }

    /// Creates an engine whose hot functions run through `backend`.
    pub fn with_backend(policy: TierPolicy, backend: Arc<dyn OptimizedBackend>) -> Self {
        Self::build(policy, Some(backend))
    }

    fn build(policy: TierPolicy, backend: Option<Arc<dyn OptimizedBackend>>) -> Self {
        Self(Arc::new(Inner {
            policy,
            backend,
            state: Mutex::new(State {
                entries: HashMap::new(),
                generation: 0,
                stats: JitStats::default(),
            }),
        }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The policy in effect.
    pub fn policy(&self) -> TierPolicy {
        self.0.policy
    }

    /// The backend, if one was configured.
    pub fn backend(&self) -> Option<&Arc<dyn OptimizedBackend>> {
        self.0.backend.as_ref()
    }

    /// The current generation. [`JitEngine::invalidate_all`] increments it.
    pub fn generation(&self) -> u64 {
        self.state().generation
    }

    /// Activity counters.
    pub fn stats(&self) -> JitStats {
        self.state().stats
    }

    /// Records one call of `template` and returns the valid artifact to run,
    /// compiling it first if the policy says so.
    ///
    /// Returns `None` when the call should run in the baseline VM.
    pub fn on_call(&self, template: &FunctionTemplate) -> Option<Arc<CompiledArtifact>> {
        let id = Arc::as_ptr(&template.chunk) as usize;
        let mut state = self.state();
        let generation = state.generation;
        if !state.entries.contains_key(&id) {
            if state.entries.len() >= self.0.policy.max_tracked_functions {
                return None;
            }
            state.entries.insert(
                id,
                Entry {
                    _chunk: Arc::clone(&template.chunk),
                    calls: 0,
                    state: EntryState::Profiling,
                },
            );
        }
        // Retire an artifact that was invalidated behind our back.
        let stale = matches!(
            &state.entries[&id].state,
            EntryState::Compiled(artifact) if !artifact.validity.is_valid()
        );
        if stale {
            state.stats.invalidations += 1;
            state.entries.get_mut(&id).expect("present").state = EntryState::Profiling;
        }
        let entry = state.entries.get_mut(&id).expect("present");
        entry.calls += 1;
        let calls = entry.calls;
        let artifact_state = match &entry.state {
            EntryState::Profiling => ArtifactState::Missing,
            EntryState::Compiled(_) => ArtifactState::Valid,
            EntryState::Rejected(_) => ArtifactState::Rejected,
        };
        let decision = self.0.policy.select(TierInput {
            bytecode_available: true,
            calls,
            artifact: artifact_state,
        });
        if decision.compile {
            match lower_function(template) {
                Ok(ir) => {
                    let artifact = Arc::new(CompiledArtifact {
                        key: CodeKey {
                            chunk_id: id,
                            generation,
                        },
                        ir,
                        validity: CodeValidity::new(),
                        chunk: Arc::clone(&template.chunk),
                    });
                    state.entries.get_mut(&id).expect("present").state =
                        EntryState::Compiled(Arc::clone(&artifact));
                    state.stats.compiled += 1;
                    return Some(artifact);
                }
                Err(error) => {
                    log::debug!("function `{}` stays in the VM: {error}", template.name);
                    state.entries.get_mut(&id).expect("present").state =
                        EntryState::Rejected(error);
                    state.stats.rejected += 1;
                    return None;
                }
            }
        }
        if decision.tier == ExecutionTier::Optimized
            && let EntryState::Compiled(artifact) = &state.entries[&id].state
        {
            let artifact = Arc::clone(artifact);
            state.stats.cache_hits += 1;
            return Some(artifact);
        }
        None
    }

    /// The tier a call of `template` would use right now, without recording
    /// the call or compiling.
    pub fn tier_for(&self, template: &FunctionTemplate) -> ExecutionTier {
        let id = Arc::as_ptr(&template.chunk) as usize;
        let state = self.state();
        let (calls, artifact) = match state.entries.get(&id) {
            None => (0, ArtifactState::Missing),
            Some(entry) => (
                entry.calls + 1,
                match &entry.state {
                    EntryState::Compiled(artifact) if artifact.validity.is_valid() => {
                        ArtifactState::Valid
                    }
                    EntryState::Rejected(_) => ArtifactState::Rejected,
                    _ => ArtifactState::Missing,
                },
            ),
        };
        let decision = self.0.policy.select(TierInput {
            bytecode_available: true,
            calls: calls.max(1),
            artifact,
        });
        if decision.compile && self.0.backend.is_none() {
            return ExecutionTier::Baseline;
        }
        decision.tier
    }

    /// Returns the valid cached artifact for `chunk`, if any, without
    /// recording a call.
    pub fn artifact(&self, chunk: &Arc<Chunk>) -> Option<Arc<CompiledArtifact>> {
        let id = Arc::as_ptr(chunk) as usize;
        match &self.state().entries.get(&id)?.state {
            EntryState::Compiled(artifact) if artifact.validity.is_valid() => {
                Some(Arc::clone(artifact))
            }
            _ => None,
        }
    }

    /// Why lowering rejected `chunk`'s function, if it was rejected.
    pub fn rejection(&self, chunk: &Arc<Chunk>) -> Option<LowerError> {
        let id = Arc::as_ptr(chunk) as usize;
        match &self.state().entries.get(&id)?.state {
            EntryState::Rejected(error) => Some(error.clone()),
            _ => None,
        }
    }

    /// Retires everything cached for one function body: its artifact is
    /// marked invalid and its profile and any cached rejection are dropped.
    /// Returns whether anything was cached.
    pub fn invalidate(&self, chunk: &Arc<Chunk>) -> bool {
        let id = Arc::as_ptr(chunk) as usize;
        let mut state = self.state();
        let Some(entry) = state.entries.remove(&id) else {
            return false;
        };
        if let EntryState::Compiled(artifact) = entry.state {
            artifact.validity.invalidate();
            state.stats.invalidations += 1;
        }
        true
    }

    /// Retires every artifact and starts a new generation. Call this when
    /// realm state changes in a way compiled code could have depended on.
    pub fn invalidate_all(&self) {
        let mut state = self.state();
        let entries = std::mem::take(&mut state.entries);
        for entry in entries.into_values() {
            if let EntryState::Compiled(artifact) = entry.state {
                artifact.validity.invalidate();
                state.stats.invalidations += 1;
            }
        }
        state.generation += 1;
    }

    pub(crate) fn note_optimized(&self) {
        self.state().stats.optimized_calls += 1;
    }

    pub(crate) fn note_declined(&self) {
        self.state().stats.declined_calls += 1;
    }
}
