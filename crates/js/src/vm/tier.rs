//! Connecting the VM to the tier policy, profiler, code cache, and backend.

use super::Vm;
use crate::bytecode::FunctionTemplate;
use crate::jit::{BackendOutcome, CallRequest, CompiledArtifact, FunctionCounters, JitEngine};
use crate::{JsError, JsErrorCategory, JsResult, Value};
use std::sync::Arc;

/// What [`Vm::profile_call`] decided for a call.
pub(super) enum Profiled {
    /// The optimized tier completed the call with this value; its charges are
    /// already applied.
    Completed(Value),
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
        template: &FunctionTemplate,
        optimizable: bool,
        receiver: &Value,
        arguments: &[Value],
    ) -> JsResult<Profiled> {
        let Some(engine) = self.jit.clone() else {
            return Ok(Profiled::Run(None));
        };
        let plan = engine.on_call(template, optimizable);
        if let Some(artifact) = plan.artifact
            && let Some(value) = self.run_optimized(&engine, &artifact, receiver, arguments)?
        {
            return Ok(Profiled::Completed(value));
        }
        Ok(Profiled::Run(plan.counters))
    }

    /// Runs one call through the backend, or returns `Ok(None)` when the VM
    /// must run it itself. A backend that completes is charged to the VM's
    /// budgets; one that overdraws gets the normal limit error.
    fn run_optimized(
        &mut self,
        engine: &JitEngine,
        artifact: &CompiledArtifact,
        receiver: &Value,
        arguments: &[Value],
    ) -> JsResult<Option<Value>> {
        let Some(backend) = engine.backend() else {
            return Ok(None);
        };
        // An optimized call is not a frame, but it must obey the same depth
        // limit; let the VM raise that error from its own call path.
        if self.callers.len() + 1 >= self.call_depth_limit {
            return Ok(None);
        }
        let request = CallRequest {
            receiver,
            arguments,
            steps_available: self.steps_remaining,
            loop_iterations_available: self.loop_iterations_remaining,
        };
        match backend.run(artifact, &request) {
            BackendOutcome::Declined => {
                engine.note_declined();
                Ok(None)
            }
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
                result.map(Some)
            }
        }
    }
}
