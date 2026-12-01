//! Connecting the VM to the tier policy, code cache, and backend.

use super::Vm;
use crate::bytecode::FunctionTemplate;
use crate::jit::{BackendOutcome, CallRequest, JitEngine};
use crate::{JsError, JsErrorCategory, JsResult, Value};

impl Vm {
    /// Attaches (or detaches, with `None`) the engine that picks tiers and
    /// caches compiled code for this VM. The engine may be shared with other
    /// VMs; it survives across [`Vm::execute`] calls, which is what lets
    /// repeated executions reuse compiled code.
    pub fn set_jit_engine(&mut self, engine: Option<JitEngine>) {
        self.jit = engine;
    }

    /// The attached engine, if any.
    pub fn jit_engine(&self) -> Option<&JitEngine> {
        self.jit.as_ref()
    }

    /// Offers a bytecode call to the optimized tier.
    ///
    /// Returns `Ok(Some(value))` when a backend completed the call (its
    /// charges already applied), `Ok(None)` when the VM must run the call
    /// itself, and `Err` for the error the call produced or a budget the
    /// backend overdrew.
    ///
    /// Nothing here changes what a script observes: the optimized tier is
    /// only offered calls that need no captured bindings, and the VM keeps
    /// ownership of the call-depth check, limit accounting, and error
    /// delivery.
    pub(super) fn try_optimized_call(
        &mut self,
        template: &FunctionTemplate,
        receiver: &Value,
        arguments: &[Value],
    ) -> JsResult<Option<Value>> {
        let Some(engine) = self.jit.clone() else {
            return Ok(None);
        };
        let Some(artifact) = engine.on_call(template) else {
            return Ok(None);
        };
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
        match backend.run(&artifact, &request) {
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
