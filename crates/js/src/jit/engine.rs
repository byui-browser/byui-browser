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

use super::deopt::DeoptExit;
use super::guard::CodeValidity;
use super::ir::IrFunction;
use super::lower::{LowerError, lower_function};
use super::osr::{LoopKey, LoopRecord, OsrArtifact, OsrEntry, OsrOutcome, OsrRejection};
use super::profile::{FunctionCounters, ProfileSnapshot, RequestSink, TierUpRequest};
use crate::bytecode::{Chunk, FunctionTemplate};
use crate::{JsResult, Value};
use std::any::Any;
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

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
    /// Loop iterations (backward jumps) observed so far.
    pub loop_iterations: u64,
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
/// | yes               | `Missing`       | hot                 | `Optimized`, `compile = true`          |
/// | yes               | `Missing`       | not hot             | `Baseline`                             |
///
/// A function is *hot* when its call count reaches `promote_after_calls` or
/// its loop iteration count reaches `promote_after_loop_iterations`. A
/// threshold of `0` disables that trigger.
///
/// # Defaults
///
/// | field                          | default | meaning                              |
/// |--------------------------------|---------|--------------------------------------|
/// | `profiling`                    | `true`  | count calls and loop iterations      |
/// | `promote_after_calls`          | `50`    | hot after 50 calls                   |
/// | `promote_after_loop_iterations`| `1000`  | hot after 1000 backward jumps        |
/// | `max_tracked_functions`        | `4096`  | bound on counted/cached functions    |
/// | `max_pending_requests`         | `64`    | bound on undrained tier-up requests  |
/// | `promote_after_toplevel_loop_iterations` | `1000` | OSR attempt after 1000 backward jumps of one top-level loop |
/// | `max_tracked_loops`            | `256`   | bound on counted/recorded top-level loops |
///
/// With `profiling` off the engine records nothing and never compiles; use
/// [`TierPolicy::disabled`]. Not attaching an engine to the VM at all costs
/// one `None` check per call and per backward jump.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TierPolicy {
    /// Whether the engine counts execution and compiles hot functions.
    pub profiling: bool,
    /// Calls after which a function is considered hot and compiled. `0`
    /// disables the call trigger.
    pub promote_after_calls: u64,
    /// Loop iterations (backward jumps, summed over all calls of a function)
    /// after which a function is considered hot. `0` disables the loop
    /// trigger. A hot loop does not switch tiers mid-run; the function is
    /// compiled on its next call.
    pub promote_after_loop_iterations: u64,
    /// Most distinct functions the engine tracks. Further functions simply
    /// stay in the baseline tier, which bounds memory.
    pub max_tracked_functions: usize,
    /// Most tier-up requests kept until [`JitEngine::take_tier_up_requests`]
    /// drains them. Later requests are dropped and counted.
    pub max_pending_requests: usize,
    /// Backward jumps of one top-level script loop, within one execution,
    /// after which the VM tries to enter optimized code at that loop (on-stack
    /// replacement, see [`OsrEntry`]). The count is per loop header and per
    /// execution, stops at this value, and so triggers at most one attempt
    /// per loop per execution. `0` disables top-level loop OSR.
    pub promote_after_toplevel_loop_iterations: u64,
    /// Most distinct top-level loops counted in one execution, and most
    /// [`LoopRecord`]s the engine keeps. Loops beyond the bound are never
    /// promoted, which bounds memory.
    pub max_tracked_loops: usize,
}

impl Default for TierPolicy {
    fn default() -> Self {
        Self {
            profiling: true,
            promote_after_calls: 50,
            promote_after_loop_iterations: 1000,
            max_tracked_functions: 4096,
            max_pending_requests: 64,
            promote_after_toplevel_loop_iterations: 1000,
            max_tracked_loops: 256,
        }
    }
}

impl TierPolicy {
    /// A policy that profiles and compiles nothing.
    pub fn disabled() -> Self {
        Self {
            profiling: false,
            ..Self::default()
        }
    }

    /// Whether `calls` and `loop_iterations` make a function hot.
    pub fn is_hot(&self, calls: u64, loop_iterations: u64) -> bool {
        (self.promote_after_calls > 0 && calls >= self.promote_after_calls)
            || (self.promote_after_loop_iterations > 0
                && loop_iterations >= self.promote_after_loop_iterations)
    }

    /// Applies the policy table above.
    pub fn select(&self, input: TierInput) -> TierDecision {
        let (tier, compile) = if !input.bytecode_available {
            (ExecutionTier::Interpreter, false)
        } else {
            match input.artifact {
                ArtifactState::Valid => (ExecutionTier::Optimized, false),
                ArtifactState::Rejected => (ExecutionTier::Baseline, false),
                ArtifactState::Missing if self.is_hot(input.calls, input.loop_iterations) => {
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
    /// Private storage for the [`OptimizedBackend`] (for example its
    /// compiled code), so backend state lives exactly as long as the
    /// artifact: when the engine drops or replaces the artifact, the data is
    /// dropped with it. Engines leave it empty.
    pub backend_data: BackendSlot,
}

/// A write-once cell a backend uses to keep per-artifact data. See
/// [`CompiledArtifact::backend_data`].
#[derive(Default)]
pub struct BackendSlot(OnceLock<Box<dyn Any + Send + Sync>>);

impl BackendSlot {
    /// Returns the stored value, creating it with `init` on first use. At
    /// most one `init` runs even with concurrent callers. Returns `None` if
    /// a value of a different type was stored first (another backend).
    pub fn get_or_init<T: Any + Send + Sync>(&self, init: impl FnOnce() -> T) -> Option<&T> {
        self.0.get_or_init(|| Box::new(init())).downcast_ref::<T>()
    }

    /// Whether a value has been stored.
    pub fn is_set(&self) -> bool {
        self.0.get().is_some()
    }
}

impl fmt::Debug for BackendSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BackendSlot")
            .field("set", &self.is_set())
            .finish()
    }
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
    /// The VM's call-depth limit, to copy into
    /// [`RemainingBudget::call_depth_limit`](super::RemainingBudget::call_depth_limit)
    /// when deoptimizing.
    pub call_depth_limit: u64,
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
    /// Left optimized code part-way through the call, for example because a
    /// guard failed. The VM continues the call from the described safe point
    /// (see [`DeoptExit`]); nothing the backend did before the safe point is
    /// repeated.
    Deoptimized(Box<DeoptExit>),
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
/// - **Deoptimizing is final too.** [`BackendOutcome::Deoptimized`] may be
///   returned after observable effects, but only with a [`DeoptExit`] whose
///   safe point precedes every effect the VM would still perform and
///   follows every effect already performed. The backend must have
///   materialized every operand, local, and frame the VM needs, and must
///   report the budget left after the work it already did (steps and loop
///   iterations never more than [`CallRequest`] offered). An exit that fails
///   validation ends the call with a [`JsErrorCategory::Jit`](crate::JsErrorCategory::Jit)
///   error and is never resumed.
/// - **Do not convert errors into deoptimization.** Thrown values, host
///   errors, and limit errors are `Completed` results (or are raised by the
///   VM after resuming); only a guard failure or an unsupported operation is
///   a reason to deoptimize.
/// - **Check validity.** Do not run an artifact whose
///   [`CompiledArtifact::validity`] is invalid.
pub trait OptimizedBackend: Send + Sync {
    /// Runs one call, or declines it.
    fn run(&self, artifact: &CompiledArtifact, request: &CallRequest<'_>) -> BackendOutcome;

    /// Takes over a hot top-level loop at its safe point (on-stack
    /// replacement), or declines.
    ///
    /// The contract is on [`OsrEntry`] and [`OsrOutcome`]: declining is free,
    /// charges must equal the VM's, and a backend that leaves optimized code
    /// does so through [`OsrOutcome::Deopt`] at a safe point. Do not run an
    /// artifact whose [`OsrArtifact::validity`] is invalid.
    ///
    /// The default declines, so existing backends are unaffected.
    fn enter_loop(&self, artifact: &OsrArtifact, entry: &OsrEntry) -> OsrOutcome {
        let _ = (artifact, entry);
        OsrOutcome::Declined
    }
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
    /// Calls a backend deoptimized and the VM resumed.
    pub deoptimized_calls: u64,
    /// Deoptimization exits refused because they failed validation.
    pub rejected_exits: u64,
    /// Tier-up requests generated (including any dropped).
    pub tier_up_requests: u64,
    /// Tier-up requests dropped because the pending queue was full.
    pub dropped_requests: u64,
    /// Top-level loops a backend took over (on-stack replacement).
    pub osr_entries: u64,
    /// OSR runs that finished the script in optimized code.
    pub osr_completed: u64,
    /// OSR runs that came back to the VM.
    pub osr_deopts: u64,
    /// Loops recorded as not enterable.
    pub osr_rejections: u64,
    /// Backward jumps of top-level loops that were not counted because the
    /// per-execution loop bound was reached.
    pub osr_untracked_back_edges: u64,
}

enum EntryState {
    Profiling,
    Compiled(Arc<CompiledArtifact>),
    Rejected(LowerError),
}

struct Entry {
    /// Keeps the chunk (and so the key) alive.
    _chunk: Arc<Chunk>,
    counters: Arc<FunctionCounters>,
    state: EntryState,
}

struct State {
    entries: HashMap<usize, Entry>,
    loops: HashMap<LoopKey, LoopRecord>,
    osr_validity: CodeValidity,
    generation: u64,
    stats: JitStats,
}

/// What the engine decided for one call.
#[derive(Debug, Default)]
pub struct CallPlan {
    /// The function's counters, to feed loop iterations while it runs.
    /// `None` when profiling is off or the function is not tracked.
    pub counters: Option<Arc<FunctionCounters>>,
    /// A valid artifact to offer to the backend, if the function is
    /// optimizable and compiled.
    pub artifact: Option<Arc<CompiledArtifact>>,
}

struct Inner {
    policy: TierPolicy,
    requests: Arc<RequestSink>,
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
            requests: Arc::new(RequestSink::new(policy.max_pending_requests)),
            backend,
            state: Mutex::new(State {
                entries: HashMap::new(),
                loops: HashMap::new(),
                osr_validity: CodeValidity::new(),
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
        let mut stats = self.state().stats;
        stats.tier_up_requests = self.0.requests.total();
        stats.dropped_requests = self.0.requests.dropped();
        stats
    }

    /// Records one call of `template`, then decides what the VM should do
    /// with it.
    ///
    /// The plan's `counters` let the VM count loop iterations while the call
    /// runs. Its `artifact` is a valid compiled artifact when `optimizable`
    /// is true and the function is (or just became) compiled; the engine
    /// compiles when the policy says the function is hot. With profiling off
    /// this does nothing and returns an empty plan.
    pub fn on_call(&self, template: &FunctionTemplate, optimizable: bool) -> CallPlan {
        if !self.0.policy.profiling {
            return CallPlan::default();
        }
        let id = Arc::as_ptr(&template.chunk) as usize;
        let mut state = self.state();
        let generation = state.generation;
        if !state.entries.contains_key(&id) {
            if state.entries.len() >= self.0.policy.max_tracked_functions {
                return CallPlan::default();
            }
            let counters = Arc::new(FunctionCounters::new(
                CodeKey {
                    chunk_id: id,
                    generation,
                },
                template.name.clone(),
                self.0.policy.promote_after_calls,
                self.0.policy.promote_after_loop_iterations,
                Arc::clone(&self.0.requests),
            ));
            state.entries.insert(
                id,
                Entry {
                    _chunk: Arc::clone(&template.chunk),
                    counters,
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
        entry.counters.record_call();
        let counters = Arc::clone(&entry.counters);
        let snapshot = counters.snapshot();
        let artifact_state = match &entry.state {
            EntryState::Profiling => ArtifactState::Missing,
            EntryState::Compiled(_) => ArtifactState::Valid,
            EntryState::Rejected(_) => ArtifactState::Rejected,
        };
        let plan = |artifact| CallPlan {
            counters: Some(Arc::clone(&counters)),
            artifact,
        };
        if !optimizable {
            return plan(None);
        }
        let decision = self.0.policy.select(TierInput {
            bytecode_available: true,
            calls: snapshot.calls,
            loop_iterations: snapshot.loop_iterations,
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
                        backend_data: BackendSlot::default(),
                    });
                    state.entries.get_mut(&id).expect("present").state =
                        EntryState::Compiled(Arc::clone(&artifact));
                    state.stats.compiled += 1;
                    return plan(Some(artifact));
                }
                Err(error) => {
                    log::debug!("function `{}` stays in the VM: {error}", template.name);
                    state.entries.get_mut(&id).expect("present").state =
                        EntryState::Rejected(error);
                    state.stats.rejected += 1;
                    return plan(None);
                }
            }
        }
        if decision.tier == ExecutionTier::Optimized
            && let EntryState::Compiled(artifact) = &state.entries[&id].state
        {
            let artifact = Arc::clone(artifact);
            state.stats.cache_hits += 1;
            return plan(Some(artifact));
        }
        plan(None)
    }

    /// The tier a call of `template` would use right now, without recording
    /// the call or compiling.
    pub fn tier_for(&self, template: &FunctionTemplate) -> ExecutionTier {
        if !self.0.policy.profiling {
            return ExecutionTier::Baseline;
        }
        let id = Arc::as_ptr(&template.chunk) as usize;
        let state = self.state();
        let (calls, loop_iterations, artifact) = match state.entries.get(&id) {
            None => (1, 0, ArtifactState::Missing),
            Some(entry) => {
                let snapshot = entry.counters.snapshot();
                let next = if self.0.policy.promote_after_calls > snapshot.calls {
                    snapshot.calls + 1
                } else {
                    snapshot.calls
                };
                (
                    next,
                    snapshot.loop_iterations,
                    match &entry.state {
                        EntryState::Compiled(artifact) if artifact.validity.is_valid() => {
                            ArtifactState::Valid
                        }
                        EntryState::Rejected(_) => ArtifactState::Rejected,
                        _ => ArtifactState::Missing,
                    },
                )
            }
        };
        let decision = self.0.policy.select(TierInput {
            bytecode_available: true,
            calls,
            loop_iterations,
            artifact,
        });
        if decision.compile && self.0.backend.is_none() {
            return ExecutionTier::Baseline;
        }
        decision.tier
    }

    /// Removes and returns the pending tier-up requests, oldest first.
    ///
    /// Requests are deterministic: they depend only on the program, the
    /// policy thresholds, and the order the VM executes work in.
    pub fn take_tier_up_requests(&self) -> Vec<TierUpRequest> {
        self.0.requests.drain()
    }

    /// The counters for `chunk`'s function, if it is tracked.
    pub fn profile(&self, chunk: &Arc<Chunk>) -> Option<ProfileSnapshot> {
        let id = Arc::as_ptr(chunk) as usize;
        Some(self.state().entries.get(&id)?.counters.snapshot())
    }

    /// Number of functions currently tracked.
    pub fn tracked_functions(&self) -> usize {
        self.state().entries.len()
    }

    /// A new engine with `policy`, the same backend, and an empty cache.
    pub fn with_policy(&self, policy: TierPolicy) -> Self {
        Self::build(policy, self.0.backend.clone())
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
    ///
    /// It also forgets every recorded top-level loop (including rejections)
    /// and invalidates the [`OsrArtifact`]s of executions in flight, so a
    /// backend refuses to start or continue optimized loop code.
    pub fn invalidate_all(&self) {
        let mut state = self.state();
        state.loops.clear();
        let retired = std::mem::take(&mut state.osr_validity);
        retired.invalidate();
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

    pub(crate) fn note_deoptimized(&self) {
        self.state().stats.deoptimized_calls += 1;
    }

    pub(crate) fn note_rejected_exit(&self) {
        self.state().stats.rejected_exits += 1;
    }

    pub(crate) fn note_declined(&self) {
        self.state().stats.declined_calls += 1;
    }

    // ---- top-level loop OSR bookkeeping (see the `osr` module) ----

    /// The record for a top-level loop, if the engine has one.
    pub fn loop_record(&self, key: &LoopKey) -> Option<LoopRecord> {
        self.state().loops.get(key).cloned()
    }

    /// Every recorded top-level loop, ordered by key so the result is
    /// deterministic.
    pub fn loop_records(&self) -> Vec<LoopRecord> {
        let mut records: Vec<_> = self.state().loops.values().cloned().collect();
        records.sort_by_key(|record| record.key);
        records
    }

    /// Why a top-level loop is not entered in optimized code, if known.
    pub fn osr_rejection(&self, key: &LoopKey) -> Option<OsrRejection> {
        self.state().loops.get(key)?.rejection.clone()
    }

    /// Number of top-level loops the engine records.
    pub fn tracked_loops(&self) -> usize {
        self.state().loops.len()
    }

    /// The validity flag shared by this generation's OSR artifacts.
    pub(crate) fn osr_validity(&self) -> CodeValidity {
        self.state().osr_validity.clone()
    }

    /// Whether the VM should count top-level loops for OSR.
    pub(crate) fn osr_enabled(&self) -> bool {
        self.0.policy.profiling && self.0.policy.promote_after_toplevel_loop_iterations > 0
    }

    fn loop_slot(state: &mut State, key: LoopKey, max: usize) -> Option<&mut LoopRecord> {
        if !state.loops.contains_key(&key) && state.loops.len() >= max {
            return None;
        }
        Some(state.loops.entry(key).or_insert(LoopRecord {
            key,
            entries: 0,
            deopts: 0,
            rejection: None,
        }))
    }

    pub(crate) fn osr_record_rejection(&self, key: LoopKey, rejection: OsrRejection) {
        let max = self.0.policy.max_tracked_loops;
        let mut state = self.state();
        if let Some(record) = Self::loop_slot(&mut state, key, max)
            && record.rejection.is_none()
        {
            record.rejection = Some(rejection);
            state.stats.osr_rejections += 1;
        }
    }

    pub(crate) fn osr_record_entry(&self, key: LoopKey, completed: bool) {
        let max = self.0.policy.max_tracked_loops;
        let mut state = self.state();
        state.stats.osr_entries += 1;
        if completed {
            state.stats.osr_completed += 1;
        } else {
            state.stats.osr_deopts += 1;
        }
        if let Some(record) = Self::loop_slot(&mut state, key, max) {
            record.entries += 1;
            if !completed {
                record.deopts += 1;
            }
        }
    }

    pub(crate) fn osr_note_untracked(&self, back_edges: u64) {
        self.state().stats.osr_untracked_back_edges += back_edges;
    }
}
