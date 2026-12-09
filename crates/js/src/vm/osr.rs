//! Entering optimized code at a hot top-level loop, and coming back.
//!
//! The contract is described in [`crate::jit`]'s `osr` module and in
//! `docs/jit-osr.md`. Everything here only decides *whether* to transfer
//! control and applies the answer; it never changes what the program means.

use super::resume::rebuild_frame;
use super::{Handler, Vm};
use crate::jit::{
    DeoptReason, DeoptState, FrameState, HandlerState, LoopKey, OsrArtifact, OsrEntry, OsrOutcome,
    OsrRejection, OsrSession, RemainingBudget, ReturnKind, SlotState, lower_chunk,
};
use crate::{JsError, JsErrorCategory, JsResult, Value};
use std::sync::Arc;

/// What the VM does after a backward jump was offered to the OSR machinery.
pub(super) enum OsrStep {
    /// Keep running the loop in the VM.
    Stay,
    /// Optimized code finished the program with this value.
    Finished(Value),
    /// The VM state was replaced; continue at the running frame's resume
    /// offset.
    Resume,
}

impl Vm {
    /// Opens the loop accounting of a new execution when an engine that
    /// profiles top-level loops is attached.
    pub(super) fn start_osr_session(&mut self) {
        self.osr = match &self.jit {
            Some(engine) if engine.osr_enabled() => {
                let policy = engine.policy();
                Some(OsrSession::new(
                    policy.promote_after_toplevel_loop_iterations,
                    policy.max_tracked_loops,
                    Arc::clone(&self.frame.chunk),
                    engine.osr_validity(),
                ))
            }
            _ => None,
        };
    }

    /// Ends the execution's loop accounting, dropping its chunk and IR.
    pub(super) fn finish_osr_session(&mut self) {
        if let (Some(session), Some(engine)) = (self.osr.take(), &self.jit)
            && session.untracked > 0
        {
            engine.osr_note_untracked(session.untracked);
        }
    }

    /// Counts a backward jump to `header` and, on the iteration that makes
    /// the loop hot, tries to enter optimized code. The jump has already
    /// been charged; the safe point is the instruction at `header`.
    pub(super) fn loop_back_edge(&mut self, header: usize) -> JsResult<OsrStep> {
        if self.frame.callee.is_some() {
            return Ok(OsrStep::Stay);
        }
        let Some(engine) = self.jit.clone() else {
            return Ok(OsrStep::Stay);
        };
        let key = {
            let Some(session) = self.osr.as_mut() else {
                return Ok(OsrStep::Stay);
            };
            if !session.on_back_edge(header) {
                return Ok(OsrStep::Stay);
            }
            if !session.validity.is_valid() {
                // Invalidated mid-execution: not a property of the loop, so
                // it is not recorded.
                return Ok(OsrStep::Stay);
            }
            LoopKey {
                script: session.script(),
                header,
            }
        };
        if engine
            .loop_record(&key)
            .is_some_and(|record| record.rejection.is_some())
        {
            return Ok(OsrStep::Stay);
        }
        let (artifact, backend) = match self.prepare_entry(key, &engine) {
            Ok(prepared) => prepared,
            Err(rejection) => {
                log::debug!("loop at offset {header} stays in the VM: {rejection}");
                engine.osr_record_rejection(key, rejection);
                return Ok(OsrStep::Stay);
            }
        };
        let budget = self.entry_budget();
        let osr_entry = match self.snapshot(key, budget) {
            Ok(snapshot) => snapshot,
            Err(rejection) => {
                engine.osr_record_rejection(key, rejection);
                return Ok(OsrStep::Stay);
            }
        };
        if !snapshot_matches(&artifact, &osr_entry) {
            engine.osr_record_rejection(key, OsrRejection::NoSafePoint);
            return Ok(OsrStep::Stay);
        }
        match backend.enter_loop(&artifact, &osr_entry) {
            OsrOutcome::Declined => {
                engine.osr_record_rejection(key, OsrRejection::BackendDeclined);
                Ok(OsrStep::Stay)
            }
            OsrOutcome::Completed {
                result,
                steps,
                loop_iterations,
            } => {
                engine.osr_record_entry(key, true);
                self.charge_osr(steps, loop_iterations)?;
                // The backend consumed the entry's handlers and stack.
                self.handlers.clear();
                self.stack.clear();
                result.map(OsrStep::Finished)
            }
            OsrOutcome::Deopt(state) => {
                engine.osr_record_entry(key, false);
                self.install_exit(state, budget)?;
                Ok(OsrStep::Resume)
            }
        }
    }

    /// Everything that can reject an entry before the VM state is copied:
    /// the backend, the frame's shape, and lowering. Returns the lowered
    /// script (built once per execution) and the backend.
    fn prepare_entry(
        &mut self,
        key: LoopKey,
        engine: &crate::jit::JitEngine,
    ) -> Result<(Arc<OsrArtifact>, Arc<dyn crate::jit::OptimizedBackend>), OsrRejection> {
        let backend = engine.backend().cloned().ok_or(OsrRejection::NoBackend)?;
        if !self.frame.iterators.is_empty() {
            return Err(OsrRejection::ActiveIterator);
        }
        if !self.frame.captures.is_empty() {
            return Err(OsrRejection::CapturedEnvironment);
        }
        for (scope, slots) in self.frame.scopes.iter().enumerate() {
            for (slot, binding) in slots.iter().enumerate() {
                if Arc::strong_count(&binding.value) > 1 {
                    return Err(OsrRejection::SharedBinding { scope, slot });
                }
            }
        }
        let session = self.osr.as_mut().expect("session checked by the caller");
        let script = key.script;
        let lowered = session
            .artifact
            .get_or_insert_with(|| match lower_chunk(&session.chunk) {
                Ok(ir) => Ok(Arc::new(OsrArtifact {
                    script,
                    ir,
                    validity: session.validity.clone(),
                    chunk: Arc::clone(&session.chunk),
                })),
                Err(error) => Err(OsrRejection::Lowering(error)),
            });
        match lowered {
            Ok(artifact) => Ok((Arc::clone(artifact), backend)),
            Err(rejection) => Err(rejection.clone()),
        }
    }

    fn entry_budget(&self) -> RemainingBudget {
        RemainingBudget {
            steps: self.steps_remaining,
            loop_iterations: self.loop_iterations_remaining,
            call_depth_limit: u64::try_from(self.call_depth_limit).unwrap_or(u64::MAX),
        }
    }

    /// Copies the running frame into an [`OsrEntry`] resuming at the loop
    /// header. The VM state is left untouched.
    fn snapshot(&self, key: LoopKey, budget: RemainingBudget) -> Result<OsrEntry, OsrRejection> {
        let scopes = self
            .frame
            .scopes
            .iter()
            .map(|scope| {
                scope
                    .iter()
                    .map(|slot| SlotState {
                        value: slot
                            .value
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .clone(),
                        kind: slot.kind,
                    })
                    .collect()
            })
            .collect();
        let mut state = DeoptState::new(DeoptReason::Explicit("loop entry"), budget);
        state.frames.push(FrameState {
            chunk: Arc::clone(&self.frame.chunk),
            resume_offset: key.header,
            scopes,
            stack_base: self.frame.stack_base,
            this: self.frame.this.clone(),
            arguments: self.frame.arguments.clone(),
            callee: None,
            new_target: None,
            method_without_receiver: self.frame.method_without_receiver,
            mode: ReturnKind::Call,
        });
        state.stack = self.stack.clone();
        state.handlers = self
            .handlers
            .iter()
            .map(|handler| HandlerState {
                target: handler.target,
                frame_depth: handler.frame_depth,
                stack_height: handler.stack_height,
                scope_depth: handler.scope_depth,
            })
            .collect();
        state.validate().map_err(|_| OsrRejection::NoSafePoint)?;
        Ok(OsrEntry { key, state })
    }

    /// Charges work a backend did, exactly as the VM would have.
    fn charge_osr(&mut self, steps: u64, loop_iterations: u64) -> JsResult<()> {
        if steps > self.steps_remaining {
            self.steps_remaining = 0;
            return Err(JsError::with_context(
                JsErrorCategory::Limit,
                "Script exceeded the evaluation step limit",
                "bytecode instruction budget",
            ));
        }
        if loop_iterations > self.loop_iterations_remaining {
            self.loop_iterations_remaining = 0;
            return Err(JsError::with_context(
                JsErrorCategory::Limit,
                "Script exceeded the loop iteration limit",
                "bytecode loop iteration",
            ));
        }
        self.steps_remaining -= steps;
        self.loop_iterations_remaining -= loop_iterations;
        Ok(())
    }

    /// Replaces the VM's frames, stack, handlers, and budget with the state
    /// optimized code left in, after checking it is one this execution can
    /// continue from.
    fn install_exit(&mut self, state: DeoptState, entry: RemainingBudget) -> JsResult<()> {
        let invalid = |detail: String| JsError::runtime(format!("invalid OSR exit: {detail}"));
        state
            .validate()
            .map_err(|error| invalid(error.to_string()))?;
        if !Arc::ptr_eq(&state.frames[0].chunk, &self.frame.chunk) {
            return Err(invalid("the state runs a different script".into()));
        }
        if state.budget.steps > entry.steps || state.budget.loop_iterations > entry.loop_iterations
        {
            return Err(invalid("the state has more budget than the entry".into()));
        }
        let DeoptState {
            frames,
            stack,
            handlers,
            budget,
            ..
        } = state;
        let mut rebuilt: Vec<_> = frames.into_iter().map(rebuild_frame).collect();
        let running = rebuilt.pop().expect("validated: at least one frame");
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
        Ok(())
    }
}

/// Whether the lowered code has a safe point at the entry's offset whose
/// stack and scopes have the shape of the running frame.
fn snapshot_matches(artifact: &OsrArtifact, entry: &OsrEntry) -> bool {
    let Some(site) = artifact.ir.deopt_site(entry.key.header) else {
        return false;
    };
    let frame = &entry.state.frames[0];
    site.stack.len() == entry.state.stack.len()
        && site.scopes.len() == frame.scopes.len()
        && site
            .scopes
            .iter()
            .zip(&frame.scopes)
            .all(|(planned, actual)| planned.len() == actual.len())
}
