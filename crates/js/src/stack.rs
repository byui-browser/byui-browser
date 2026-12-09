//! Native stack management for the recursive parser, bytecode compiler, and
//! interpreter.
//!
//! Each of those stages recurses once per nesting level, and unoptimized
//! builds use several kilobytes of native stack per level, far more than a
//! 1 MiB main thread can hold for realistic scripts. Entry points therefore
//! run on a dedicated thread with a large stack, and the compiler and
//! interpreter measure how much of it is in use so runaway recursion becomes
//! a JavaScript error instead of a process-aborting stack overflow.

use std::cell::Cell;
use std::sync::Mutex;

/// Stack reserved for the engine thread. Only touched pages are committed.
const ENGINE_STACK_BYTES: usize = 64 * 1024 * 1024;

/// Stack kept free below the interpreter's limit for host functions and for
/// frames between two depth checks.
const ENGINE_STACK_HEADROOM: usize = 8 * 1024 * 1024;

/// Conservative budget used when the engine runs on a caller's thread whose
/// stack size is unknown (only if spawning the engine thread fails).
const FALLBACK_STACK_BYTES: usize = 256 * 1024;

thread_local! {
    static STACK_BUDGET: Cell<usize> = const { Cell::new(FALLBACK_STACK_BYTES) };
}

/// Runs `task` on an engine thread with a large stack and returns its result.
///
/// Panics inside `task` are propagated to the caller. If the thread cannot be
/// spawned, `task` runs on the current thread with a small stack budget.
///
/// The regular-expression last-match record (read by `RegExp.$1` and
/// friends) is thread-local, so it is carried onto the engine thread and
/// back. So is the current realm that native built-ins call back into.
pub(crate) fn with_engine_stack<T: Send>(task: impl FnOnce() -> T + Send) -> T {
    use crate::runtime::regexp::{legacy_restore, legacy_snapshot};
    let task = Mutex::new(Some(task));
    let take_task = || {
        task.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .expect("engine task runs once")
    };
    std::thread::scope(|scope| {
        let spawned = std::thread::Builder::new()
            .name("js-engine".into())
            .stack_size(ENGINE_STACK_BYTES)
            .spawn_scoped(scope, {
                let legacy = legacy_snapshot();
                let globals = crate::runtime::intrinsics::current_globals();
                move || {
                    STACK_BUDGET.set(ENGINE_STACK_BYTES - ENGINE_STACK_HEADROOM);
                    legacy_restore(legacy);
                    let result =
                        crate::runtime::intrinsics::with_globals(globals, || take_task()());
                    (result, legacy_snapshot())
                }
            });
        match spawned {
            Ok(handle) => {
                let (result, legacy) = handle
                    .join()
                    .unwrap_or_else(|payload| std::panic::resume_unwind(payload));
                legacy_restore(legacy);
                result
            }
            Err(error) => {
                log::warn!("could not spawn engine thread, running on the caller's stack: {error}");
                take_task()()
            }
        }
    })
}

/// Tracks native stack use from the point it was created.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StackGuard {
    base: usize,
    budget: usize,
}

impl StackGuard {
    /// Starts measuring from the current stack position.
    pub(crate) fn new() -> Self {
        Self {
            base: stack_position(),
            budget: STACK_BUDGET.get(),
        }
    }

    /// Returns whether the stack has grown past this thread's budget.
    pub(crate) fn exhausted(&self) -> bool {
        self.base.abs_diff(stack_position()) > self.budget
    }
}

/// An address on the current stack frame, used only for distance arithmetic.
#[inline(never)]
fn stack_position() -> usize {
    let marker = 0_u8;
    std::hint::black_box(&marker) as *const u8 as usize
}

/// Runs `task` with a temporary native stack budget on the current thread.
///
/// Used by compiler tests to prove deep trees fail as limit errors without
/// building an AST large enough to fill the full engine stack.
#[cfg(test)]
pub(crate) fn with_budget<T>(budget: usize, task: impl FnOnce() -> T) -> T {
    STACK_BUDGET.with(|cell| {
        let previous = cell.replace(budget);
        struct Restore<'a> {
            cell: &'a Cell<usize>,
            previous: usize,
        }
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                self.cell.set(self.previous);
            }
        }
        let _restore = Restore { cell, previous };
        task()
    })
}
