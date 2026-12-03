//! Deterministic execution counters and tier-up requests.
//!
//! Counters are attached to a function body's identity (see
//! [`CodeKey`](super::CodeKey)), never to a call site or a clock. They count
//! calls and backward jumps, which are the VM's own units of work, so the same
//! program produces the same counts and the same requests on every run and on
//! every machine. See `docs/jit-profiling.md`.

use super::engine::CodeKey;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

/// Why a function was selected for compilation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TierUpReason {
    /// The function was called
    /// [`TierPolicy::promote_after_calls`](super::TierPolicy::promote_after_calls)
    /// times.
    HotCall,
    /// The function's loops took
    /// [`TierPolicy::promote_after_loop_iterations`](super::TierPolicy::promote_after_loop_iterations)
    /// backward jumps in total.
    HotLoop,
}

/// A request that a function be compiled, produced when a counter first
/// reaches its threshold.
///
/// A request does not interrupt execution: a hot loop does not switch tiers
/// mid-run. The function is compiled on its next call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TierUpRequest {
    /// The function body that became hot.
    pub key: CodeKey,
    /// The function's name, for diagnostics.
    pub function: String,
    /// Which counter crossed its threshold.
    pub reason: TierUpReason,
    /// The counter's value when it crossed (equal to the threshold).
    pub count: u64,
}

/// A point-in-time copy of a function's counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProfileSnapshot {
    /// Calls counted, never more than the call threshold when one is set.
    pub calls: u64,
    /// Backward jumps counted, never more than the loop threshold when one
    /// is set.
    pub loop_iterations: u64,
}

/// The bounded queue tier-up requests wait in until they are drained.
#[derive(Debug)]
pub(crate) struct RequestSink {
    pending: Mutex<Vec<TierUpRequest>>,
    capacity: usize,
    total: AtomicU64,
    dropped: AtomicU64,
}

impl RequestSink {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            pending: Mutex::new(Vec::new()),
            capacity,
            total: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
        }
    }

    fn push(&self, request: TierUpRequest) {
        self.total.fetch_add(1, Ordering::Relaxed);
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        if pending.len() >= self.capacity {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        pending.push(request);
    }

    pub(crate) fn drain(&self) -> Vec<TierUpRequest> {
        std::mem::take(&mut *self.pending.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub(crate) fn total(&self) -> u64 {
        self.total.load(Ordering::Relaxed)
    }

    pub(crate) fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

/// The counters of one function body.
///
/// Each counter stops at its threshold, so it is bounded without a separate
/// cap, and the request fires exactly once. A threshold of `0` disables that
/// counter entirely. Increments are relaxed atomics: cheap, and exact when one
/// thread runs the function (concurrent callers may overshoot a threshold by
/// at most the number of threads).
#[derive(Debug)]
pub struct FunctionCounters {
    calls: AtomicU64,
    loops: AtomicU64,
    call_threshold: u64,
    loop_threshold: u64,
    key: CodeKey,
    name: String,
    sink: Arc<RequestSink>,
}

impl FunctionCounters {
    pub(crate) fn new(
        key: CodeKey,
        name: String,
        call_threshold: u64,
        loop_threshold: u64,
        sink: Arc<RequestSink>,
    ) -> Self {
        Self {
            calls: AtomicU64::new(0),
            loops: AtomicU64::new(0),
            call_threshold,
            loop_threshold,
            key,
            name,
            sink,
        }
    }

    /// Counts one call.
    pub(crate) fn record_call(&self) {
        self.bump(&self.calls, self.call_threshold, TierUpReason::HotCall);
    }

    /// Counts one backward jump (one loop iteration).
    pub(crate) fn record_loop_iteration(&self) {
        self.bump(&self.loops, self.loop_threshold, TierUpReason::HotLoop);
    }

    fn bump(&self, counter: &AtomicU64, threshold: u64, reason: TierUpReason) {
        if threshold == 0 || counter.load(Ordering::Relaxed) >= threshold {
            return;
        }
        let count = counter.fetch_add(1, Ordering::Relaxed) + 1;
        if count == threshold {
            self.sink.push(TierUpRequest {
                key: self.key,
                function: self.name.clone(),
                reason,
                count,
            });
        }
    }

    /// Copies the current counts.
    pub fn snapshot(&self) -> ProfileSnapshot {
        ProfileSnapshot {
            calls: self.calls.load(Ordering::Relaxed),
            loop_iterations: self.loops.load(Ordering::Relaxed),
        }
    }
}
