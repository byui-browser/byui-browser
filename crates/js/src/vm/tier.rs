//! Connecting the VM to the tier policy, profiler, code cache, and backend.

use super::Handler;
use super::Vm;
use super::resume::rebuild_frame;
use crate::bytecode::FunctionTemplate;
use crate::jit::{
    BackendOutcome, CallRequest, CompiledArtifact, DeoptError, DeoptExit, FunctionCounters,
    JitEngine,
};
use crate::{Function, JsError, JsErrorCategory, JsResult, Value};
use std::sync::Arc;

/// What running a call in the optimized tier did.
enum Optimized {
    /// Nothing happened; the VM runs the call.
    Declined,
    /// The call finished with this value.
    Completed(Value),
    /// The call deoptimized and its frames are now on the VM's stack.
    Resumed,
}

/// The call the optimized tier was asked to run.
struct CalledFunction<'a> {
    function: &'a Function,
    template: &'a FunctionTemplate,
    receiver: &'a Value,
    arguments: &'a [Value],
    /// Offset the caller continues at once the call returns.
    resume: usize,
    /// The function's loop counters, for the first frame.
    counters: Option<&'a Arc<FunctionCounters>>,
}

/// What [`Vm::profile_call`] decided for a call.
pub(super) enum Profiled {
    /// The optimized tier completed the call with this value; its charges are
    /// already applied.
    Completed(Value),
    /// The optimized tier deoptimized part-way through the call. The VM has
    /// pushed the call's frames; the run loop continues in the innermost one.
    Resumed,
    /// The VM runs the call. The counters, if any, go on the new frame so its
    /// backward jumps are counted.
    Run(Option<Arc<FunctionCounters>>),
}

impl Vm {
    /// Attaches (or detaches, with `None`) the engine that profiles
    /// execution, picks tiers, and caches compiled code for this VM. The
    /// engine may be shared with other VMs; it survives across
    /// [`Vm::execute`] calls, which is what lets repeated executions reuse
    /// compiled code and keep accumulating counters.
    ///
    /// With no engine attached, profiling costs one `None` check per call and
    /// per backward jump.
    pub fn set_jit_engine(&mut self, engine: Option<JitEngine>) {
        self.jit = engine;
    }

    /// The attached engine, if any.
    pub fn jit_engine(&self) -> Option<&JitEngine> {
        self.jit.as_ref()
    }

    /// Counts a bytecode call and offers it to the optimized tier.
    ///
    /// Profiling never changes what the call does: it only increments
    /// counters and may queue a tier-up request. The optimized tier is only
    /// offered calls that need no captured bindings, and the VM keeps
    /// ownership of the call-depth check, limit accounting, and error
    /// delivery.
    pub(super) fn profile_call(
        &mut self,
        function: &Function,
        template: &FunctionTemplate,
        optimizable: bool,
        receiver: &Value,
        arguments: &[Value],
        resume: usize,
    ) -> JsResult<Profiled> {
        let Some(engine) = self.jit.clone() else {
            return Ok(Profiled::Run(None));
        };
        let plan = engine.on_call(template, optimizable);
        if let Some(artifact) = plan.artifact {
            let called = CalledFunction {
                function,
                template,
                receiver,
                arguments,
                resume,
                counters: plan.counters.as_ref(),
            };
            match self.run_optimized(&engine, &artifact, called)? {
                Optimized::Declined => {}
                Optimized::Completed(value) => return Ok(Profiled::Completed(value)),
                Optimized::Resumed => return Ok(Profiled::Resumed),
            }
        }
        Ok(Profiled::Run(plan.counters))
    }

    /// Runs one call through the backend. A backend that completes is
    /// charged to the VM's budgets; one that overdraws gets the normal limit
    /// error. One that deoptimizes has its frames spliced on top of the
    /// running frame (see [`Vm::resume_exit`]).
    fn run_optimized(
        &mut self,
        engine: &JitEngine,
        artifact: &CompiledArtifact,
        called: CalledFunction<'_>,
    ) -> JsResult<Optimized> {
        let Some(backend) = engine.backend() else {
            return Ok(Optimized::Declined);
        };
        // An optimized call is not a frame, but it must obey the same depth
        // limit; let the VM raise that error from its own call path.
        if self.callers.len() + 1 >= self.call_depth_limit {
            return Ok(Optimized::Declined);
        }
        let request = CallRequest {
            receiver: called.receiver,
            arguments: called.arguments,
            steps_available: self.steps_remaining,
            loop_iterations_available: self.loop_iterations_remaining,
            call_depth_limit: u64::try_from(self.call_depth_limit).unwrap_or(u64::MAX),
        };
        match backend.run(artifact, &request) {
            BackendOutcome::Declined => {
                engine.note_declined();
                Ok(Optimized::Declined)
            }
            BackendOutcome::Deoptimized(exit) => match self.resume_exit(*exit, artifact, called) {
                Ok(()) => {
                    engine.note_deoptimized();
                    Ok(Optimized::Resumed)
                }
                Err(error) => {
                    engine.note_rejected_exit();
                    Err(error)
                }
            },
            BackendOutcome::Completed {
                result,
                steps,
                loop_iterations,
            } => {
                engine.note_optimized();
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
                result.map(Optimized::Completed)
            }
        }
    }

    /// Continues a call that left optimized code part-way, by placing its
    /// frames on top of the running frame.
    ///
    /// Everything is validated before the VM is touched, so a refused exit
    /// leaves the VM exactly as it was and reports a
    /// [`JsErrorCategory::Jit`] error. On success the running frame is
    /// suspended at `resume` (the instruction after the call), the exit's
    /// frames, operands, and handlers are rebased onto the VM's call stack
    /// and operand stack, and the budgets become the exit's remaining
    /// budgets. The next instruction executed is the one at the innermost
    /// frame's resume offset, so nothing the backend already did is repeated.
    fn resume_exit(
        &mut self,
        exit: DeoptExit,
        artifact: &CompiledArtifact,
        called: CalledFunction<'_>,
    ) -> JsResult<()> {
        let refuse = |error: DeoptError| {
            JsError::with_context(
                JsErrorCategory::Jit,
                format!("invalid deoptimization exit: {error}"),
                "jit deoptimization",
            )
        };
        exit.validate_entry(artifact).map_err(refuse)?;
        let DeoptExit { mut state, .. } = exit;
        let budget = state.budget;
        let limit_matches = u64::try_from(self.call_depth_limit)
            .is_ok_and(|limit| limit == budget.call_depth_limit);
        if budget.steps > self.steps_remaining
            || budget.loop_iterations > self.loop_iterations_remaining
            || !limit_matches
        {
            return Err(refuse(DeoptError::BadBudget));
        }
        // The same rule `enter` applies to each frame it pushes: the last
        // frame the backend entered would have been refused by the VM.
        if self.callers.len() + state.frames.len() >= self.call_depth_limit {
            return Err(JsError::with_context(
                JsErrorCategory::Limit,
                "Maximum call stack size exceeded",
                "bytecode call depth",
            ));
        }
        log::debug!(
            "continuing an optimized call in the VM from {} frame(s): {:?}",
            state.frames.len(),
            state.reason
        );
        // The VM, not the backend, owns the identity of the call: the first
        // frame runs the called function with the receiver rules and
        // arguments the VM applied.
        let (this, method_without_receiver) =
            self.call_receiver(called.function, called.template, called.receiver.clone());
        let entry = &mut state.frames[0];
        entry.this = this;
        entry.method_without_receiver = method_without_receiver;
        entry.arguments = called.arguments.to_vec();
        entry.callee = Some(called.function.clone());
        entry.new_target = None;
        let stack_offset = self.stack.len();
        // Frames of the call start at the depth after the running frame.
        let depth_offset = self.callers.len() + 1;
        self.steps_remaining = budget.steps;
        self.loop_iterations_remaining = budget.loop_iterations;
        self.frame.resume = called.resume;
        let mut rebuilt: Vec<_> = state
            .frames
            .into_iter()
            .map(|mut frame| {
                frame.stack_base += stack_offset;
                rebuild_frame(frame)
            })
            .collect();
        if let Some(entry) = rebuilt.first_mut() {
            entry.profile = called.counters.cloned();
        }
        let running = rebuilt.pop().expect("validated: at least one frame");
        let caller = std::mem::replace(&mut self.frame, running);
        self.callers.push(caller);
        self.callers.extend(rebuilt);
        self.stack.extend(state.stack);
        self.handlers
            .extend(state.handlers.into_iter().map(|handler| Handler {
                target: handler.target,
                frame_depth: handler.frame_depth + depth_offset,
                stack_height: handler.stack_height + stack_offset,
                scope_depth: handler.scope_depth,
                iterator_depth: 0,
            }));
        Ok(())
    }
}
