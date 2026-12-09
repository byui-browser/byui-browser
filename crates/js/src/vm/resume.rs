//! Resuming the VM from a deoptimization record.

use super::{Frame, Handler, ReturnMode, Slot, Vm};
use crate::jit::{DeoptState, FrameState, ReturnKind};
use crate::runtime::GlobalState;
use crate::{JsError, JsResult, Value};
use std::sync::{Arc, Mutex};

impl Vm {
    /// Continues a computation that left optimized code, running the rest of
    /// it in the VM, and returns the program's completion value.
    ///
    /// `state` describes the interpreter-visible state at a safe point (see
    /// [`crate::jit`]). The VM rebuilds its frames, operand stack, exception
    /// handlers, and remaining budget exactly as recorded, then executes the
    /// instruction at the innermost frame's `resume_offset` as if it had been
    /// running there all along. Errors, handlers, nested calls, and limits
    /// therefore behave as they would have in a pure VM run; nothing is
    /// re-evaluated from source and no side effect is repeated, because a
    /// safe point precedes the instruction it names.
    ///
    /// An invalid `state` fails with a runtime error before any code runs.
    pub fn resume(&mut self, state: DeoptState) -> JsResult<Value> {
        self.resume_in(state, None)
    }

    /// Like [`Vm::resume`], keeping the realm's globals available.
    #[allow(dead_code)]
    pub(crate) fn resume_with_globals(
        &mut self,
        state: DeoptState,
        globals: GlobalState,
    ) -> JsResult<Value> {
        self.resume_in(state, Some(globals))
    }

    fn resume_in(&mut self, state: DeoptState, globals: Option<GlobalState>) -> JsResult<Value> {
        state
            .validate()
            .map_err(|error| JsError::runtime(format!("invalid deoptimization state: {error}")))?;
        log::debug!(
            "resuming in the VM from {} frame(s): {:?}",
            state.frames.len(),
            state.reason
        );
        let DeoptState {
            frames,
            stack,
            handlers,
            budget,
            ..
        } = state;
        let mut rebuilt: Vec<Frame> = frames.into_iter().map(rebuild_frame).collect();
        let running = rebuilt.pop().expect("validated: at least one frame");
        let start = running.resume;
        self.stack = stack;
        self.callers = rebuilt;
        self.frame = running;
        self.handlers = handlers
            .into_iter()
            .map(|handler| Handler {
                target: handler.target,
                frame_depth: handler.frame_depth,
                stack_height: handler.stack_height,
                scope_depth: handler.scope_depth,
                iterator_depth: 0,
            })
            .collect();
        self.steps_remaining = budget.steps;
        self.loop_iterations_remaining = budget.loop_iterations;
        self.call_depth_limit = usize::try_from(budget.call_depth_limit).unwrap_or(usize::MAX);
        self.persistent_globals = globals.is_some();
        self.globals = globals;
        self.run_and_reset(start)
    }
}

pub(super) fn rebuild_frame(state: FrameState) -> Frame {
    let captures = state
        .callee
        .as_ref()
        .and_then(|callee| callee.captures())
        .map(|captures| captures.as_ref().clone())
        .unwrap_or_default();
    Frame {
        chunk: state.chunk,
        resume: state.resume_offset,
        scopes: state
            .scopes
            .into_iter()
            .map(|scope| {
                scope
                    .into_iter()
                    .map(|slot| Slot {
                        value: Arc::new(Mutex::new(slot.value)),
                        kind: slot.kind,
                    })
                    .collect()
            })
            .collect(),
        captures,
        iterators: Vec::new(),
        stack_base: state.stack_base,
        this: state.this,
        arguments: state.arguments,
        callee: state.callee,
        new_target: state.new_target,
        method_without_receiver: state.method_without_receiver,
        profile: None,
        mode: match state.mode {
            ReturnKind::Call => ReturnMode::Call,
            ReturnKind::Construct => ReturnMode::Construct,
            ReturnKind::SuperCall => ReturnMode::SuperCall,
        },
    }
}
