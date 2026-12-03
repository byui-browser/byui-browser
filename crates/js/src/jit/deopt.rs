//! Deoptimization records: the interpreter-visible state at a safe point.
//!
//! A *safe point* is the moment just before a bytecode instruction runs. At
//! that moment optimized code can describe everything the VM needs to
//! continue, which is what a [`DeoptState`] holds. Deoptimizing is then just
//! [`Vm::resume`](crate::Vm::resume): the VM rebuilds its frames and runs the
//! instruction at the safe point itself, in the interpreter.
//!
//! The work is split in two so the expensive part is paid at compile time:
//!
//! 1. **Static** — a [`DeoptSite`] per bytecode offset, produced by lowering
//!    and stored in [`IrFunction::deopt_sites`]. It names which IR values
//!    form the operand stack and which [`LocalId`] backs each lexical slot.
//! 2. **Dynamic** — when a guard fails, [`IrFunction::materialize_frame`]
//!    combines a site with the backend's [`RuntimeEnv`] and a
//!    [`FrameContext`] to produce a [`FrameState`] plus its operand values.
//!    Frames are assembled into a [`DeoptState`] with
//!    [`DeoptState::push_frame`].

use super::engine::{CodeKey, CompiledArtifact};
use super::guard::{GuardFailure, RuntimeEnv};
use super::ir::{IrFunction, IrOp, LocalId, ValueId};
use crate::ast::VarKind;
use crate::bytecode::Chunk;
use crate::{Function, Value};
use std::fmt;
use std::sync::Arc;

/// The static description of one safe point in an [`IrFunction`].
///
/// It is valid for the moment before the bytecode instruction at
/// `bytecode_offset` executes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeoptSite {
    /// Offset of the instruction the VM re-executes after deoptimizing.
    pub bytecode_offset: usize,
    /// The operand stack of this frame, bottom first, as IR values. The
    /// backend must keep these values available (or recomputable) here.
    pub stack: Vec<ValueId>,
    /// The lexical scopes entered by this frame, outermost first. Each entry
    /// lists the local behind every slot, or `None` for a slot not yet
    /// declared on this path.
    pub scopes: Vec<Vec<Option<LocalId>>>,
}

/// How a frame's return value is delivered to its caller.
///
/// This mirrors the VM's internal return modes.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ReturnKind {
    /// Push the returned value (an ordinary call).
    #[default]
    Call,
    /// Apply the constructor return rules, then push the result (`new`).
    Construct,
    /// Like [`ReturnKind::Construct`], and also bind the result as the
    /// caller's `this` (`super(...)`).
    SuperCall,
}

/// The state of one lexical binding slot.
#[derive(Debug, Clone, PartialEq)]
pub struct SlotState {
    /// The binding's value, or `None` while it is uninitialized (in its
    /// temporal dead zone) or undeclared.
    pub value: Option<Value>,
    /// The declaration kind, or `None` for a slot not yet declared.
    pub kind: Option<VarKind>,
}

/// An active exception handler, as registered by `EnterTry`.
///
/// These fields restate the VM's handler record; see
/// [`Instruction::EnterTry`](crate::bytecode::Instruction::EnterTry).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandlerState {
    /// Offset, in the registering frame's chunk, that receives the thrown
    /// value.
    pub target: usize,
    /// Index into [`DeoptState::frames`] of the registering frame.
    pub frame_depth: usize,
    /// Height of [`DeoptState::stack`] to restore before delivery.
    pub stack_height: usize,
    /// Number of lexical scopes of the registering frame to keep.
    pub scope_depth: usize,
}

/// The remaining execution budget, in the VM's units.
///
/// The VM charges one step per instruction, one loop iteration per backward
/// jump, and one call-depth level per nested bytecode frame (see
/// [`Vm::execute_with_limits`](crate::Vm::execute_with_limits)). Optimized
/// code must charge the same amounts, so these are exactly what the VM would
/// have left at the safe point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemainingBudget {
    /// Instructions the VM may still execute.
    pub steps: u64,
    /// Backward jumps the VM may still take.
    pub loop_iterations: u64,
    /// The call-depth limit (not a remainder: depth is the frame count).
    pub call_depth_limit: u64,
}

/// What the compiled code knows about a frame besides its bytecode state.
#[derive(Debug, Clone)]
pub struct FrameContext {
    /// The frame's code.
    pub chunk: Arc<Chunk>,
    /// The receiver, or `None` in a derived constructor before `super(...)`.
    pub this: Option<Value>,
    /// The call arguments as passed.
    pub arguments: Vec<Value>,
    /// The running function, or `None` for a program.
    pub callee: Option<Function>,
    /// The constructor `new` was applied to, for constructor frames.
    pub new_target: Option<Function>,
    /// Whether the VM treated this call as receiver-less (see the VM's
    /// calling rules for plain functions called on host globals).
    pub method_without_receiver: bool,
    /// How the frame's result reaches its caller.
    pub mode: ReturnKind,
}

impl FrameContext {
    /// Context for a plain call: `this` is `undefined`, no arguments.
    pub fn new(chunk: Arc<Chunk>) -> Self {
        Self {
            chunk,
            this: Some(Value::Undefined),
            arguments: Vec::new(),
            callee: None,
            new_target: None,
            method_without_receiver: false,
            mode: ReturnKind::Call,
        }
    }
}

/// One reconstructed VM frame.
#[derive(Debug, Clone)]
pub struct FrameState {
    /// The frame's code.
    pub chunk: Arc<Chunk>,
    /// For the innermost frame, the offset to execute next. For a suspended
    /// caller, the offset to continue at once the callee returns.
    pub resume_offset: usize,
    /// Lexical scopes, outermost first.
    pub scopes: Vec<Vec<SlotState>>,
    /// Height of [`DeoptState::stack`] when the frame started. Set by
    /// [`DeoptState::push_frame`].
    pub stack_base: usize,
    /// The receiver; see [`FrameContext::this`].
    pub this: Option<Value>,
    /// The call arguments.
    pub arguments: Vec<Value>,
    /// The running function, or `None` for a program. Its captured bindings
    /// are taken from the function itself.
    pub callee: Option<Function>,
    /// The constructor `new` was applied to, if any.
    pub new_target: Option<Function>,
    /// See [`FrameContext::method_without_receiver`].
    pub method_without_receiver: bool,
    /// How the frame's result reaches its caller.
    pub mode: ReturnKind,
}

/// A frame plus the operand values it owns, ready for
/// [`DeoptState::push_frame`].
#[derive(Debug, Clone)]
pub struct MaterializedFrame {
    /// The reconstructed frame.
    pub frame: FrameState,
    /// The frame's operand stack, bottom first.
    pub operand_stack: Vec<Value>,
}

/// Why optimized execution stopped.
#[derive(Debug, Clone, PartialEq)]
pub enum DeoptReason {
    /// A guard failed; includes which one and where to resume.
    GuardFailed(GuardFailure),
    /// The backend left optimized code for a reason that is not a guard, for
    /// example an operation outside the optimized subset.
    Explicit(&'static str),
}

/// Everything the VM needs to continue a computation that began in
/// optimized code.
///
/// # Invariants
///
/// [`DeoptState::validate`] checks these, and [`Vm::resume`](crate::Vm::resume)
/// refuses a state that violates them:
///
/// - there is at least one frame, and the last frame is the running one;
/// - the first frame's `stack_base` is 0, bases never decrease, and none
///   exceeds `stack.len()`;
/// - every `resume_offset` and handler `target` is inside its frame's chunk;
/// - a frame with a bytecode callee runs that callee's own chunk;
/// - every handler names an existing frame and a stack height within `stack`,
///   and handlers are ordered outermost first.
///
/// Iterators are not representable: a safe point may not be inside an
/// iteration.
#[derive(Debug, Clone)]
pub struct DeoptState {
    /// Why execution left optimized code.
    pub reason: DeoptReason,
    /// Frames, outermost (program or entry call) first, running frame last.
    pub frames: Vec<FrameState>,
    /// The shared operand stack of all frames, bottom first.
    pub stack: Vec<Value>,
    /// Active exception handlers, outermost first.
    pub handlers: Vec<HandlerState>,
    /// Remaining execution budget.
    pub budget: RemainingBudget,
}

/// The identity of the safe point a backend left optimized code at.
///
/// It names the artifact (by [`CodeKey`]) and the bytecode offset of a
/// [`DeoptSite`] in that artifact's IR. The VM checks it against the artifact
/// it handed the backend, so a backend cannot resume with a record that was
/// built for different code.
///
/// For a state with one frame, `bytecode_offset` is the offset the VM
/// executes next. For a state with several frames it is the offset of the
/// call instruction the artifact's own frame is suspended in; that frame
/// continues at the next instruction once the inner frames return.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SafePoint {
    /// The artifact the backend was running.
    pub key: CodeKey,
    /// Bytecode offset of the safe point in that artifact's function.
    pub bytecode_offset: usize,
}

/// A structured exit from running optimized code: where it stopped and the
/// interpreter-visible state needed to continue in the VM.
///
/// A backend returns this inside
/// [`BackendOutcome::Deoptimized`](super::BackendOutcome::Deoptimized).
/// Unlike [`Vm::resume`](crate::Vm::resume), which restarts a whole
/// computation, the state here describes only the frames created by the
/// optimized call: the first frame is the called function and the last is the
/// innermost running frame. The VM owns the identity of the call, so it
/// overwrites the first frame's `this`, `arguments`, `callee`,
/// `new_target`, and receiver-less flag with the values of the call it
/// made; a backend may leave them at their [`FrameContext::new`] defaults. The VM places them on top of its own caller
/// frames and operand stack, so everything below the call is untouched.
#[derive(Debug, Clone)]
pub struct DeoptExit {
    /// The safe point of the artifact's own frame.
    pub safe_point: SafePoint,
    /// The frames, operand values, handlers, and remaining budget.
    ///
    /// `budget` is what the VM would have left at the safe point: the
    /// budget the call started with minus everything the backend already
    /// executed, charged in the VM's units. `frames[0].stack_base` is `0`
    /// and handler `frame_depth`/`stack_height` values are relative to this
    /// state; the VM rebases them.
    pub state: DeoptState,
}

impl DeoptExit {
    /// Checks that the exit is consistent with the artifact it came from.
    ///
    /// This runs [`DeoptState::validate`] and then checks, in this order:
    /// the safe point's key and site exist in `artifact`; the first frame is
    /// the artifact's function, called with `argument_count` arguments in
    /// [`ReturnKind::Call`] mode; the safe point agrees with the first
    /// frame's resume offset, scope shape, and operand count.
    pub fn validate_entry(&self, artifact: &CompiledArtifact) -> Result<(), DeoptError> {
        let state = &self.state;
        state.validate()?;
        let point = self.safe_point;
        if point.key != artifact.key {
            return Err(DeoptError::WrongSafePoint);
        }
        let site = artifact
            .ir
            .deopt_site(point.bytecode_offset)
            .ok_or(DeoptError::UnknownSite(point.bytecode_offset))?;
        let first = &state.frames[0];
        if !Arc::ptr_eq(&first.chunk, &artifact.chunk) || first.mode != ReturnKind::Call {
            return Err(DeoptError::WrongEntryFrame);
        }
        let shape_matches = first.scopes.len() == site.scopes.len()
            && first
                .scopes
                .iter()
                .zip(&site.scopes)
                .all(|(scope, expected)| scope.len() == expected.len());
        if !shape_matches {
            return Err(DeoptError::WrongEntryFrame);
        }
        // With inner frames the artifact's frame is suspended in a call: it
        // resumes after the call and the callee and arguments are gone.
        let (resume, expected_operands, operands) = match state.frames.get(1) {
            None => (point.bytecode_offset, site.stack.len(), state.stack.len()),
            Some(inner) => {
                let arguments = artifact
                    .ir
                    .call_argument_count(point.bytecode_offset)
                    .ok_or(DeoptError::NotACall(point.bytecode_offset))?;
                let kept = site
                    .stack
                    .len()
                    .checked_sub(arguments + 1)
                    .ok_or(DeoptError::NotACall(point.bytecode_offset))?;
                (point.bytecode_offset + 1, kept, inner.stack_base)
            }
        };
        if first.resume_offset != resume || operands != expected_operands {
            return Err(DeoptError::WrongSafePoint);
        }
        Ok(())
    }
}

/// A malformed deoptimization record or site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeoptError {
    /// The state has no frames.
    NoFrames,
    /// A frame's resume offset is outside its chunk.
    BadResumeOffset {
        /// Index of the frame.
        frame: usize,
    },
    /// A frame's stack base is not monotonic or exceeds the stack.
    BadStackBase {
        /// Index of the frame.
        frame: usize,
    },
    /// A frame's callee is not a bytecode function running that chunk.
    CalleeMismatch {
        /// Index of the frame.
        frame: usize,
    },
    /// A handler is inconsistent with the frames or stack.
    BadHandler {
        /// Index of the handler.
        index: usize,
    },
    /// The function has no deoptimization site at this offset.
    UnknownSite(usize),
    /// The environment lacks a value the site needs.
    MissingValue(ValueId),
    /// The offset passed to caller materialization is not an IR call.
    NotACall(usize),
    /// The safe point does not belong to the artifact, or disagrees with the
    /// state's first frame (resume offset or operand count).
    WrongSafePoint,
    /// The state's first frame is not a plain call of the artifact's
    /// function with the site's scope shape.
    WrongEntryFrame,
    /// The state's budget exceeds what the VM had available, or its
    /// call-depth limit differs from the VM's.
    BadBudget,
}

impl fmt::Display for DeoptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoFrames => write!(f, "state has no frames"),
            Self::BadResumeOffset { frame } => write!(f, "frame {frame} resumes outside its chunk"),
            Self::BadStackBase { frame } => write!(f, "frame {frame} has an invalid stack base"),
            Self::CalleeMismatch { frame } => {
                write!(f, "frame {frame} does not run its callee's chunk")
            }
            Self::BadHandler { index } => write!(f, "handler {index} is inconsistent"),
            Self::UnknownSite(offset) => write!(f, "no deoptimization site at offset {offset}"),
            Self::MissingValue(id) => write!(f, "no runtime value for v{}", id.0),
            Self::NotACall(offset) => write!(f, "offset {offset} is not a call"),
            Self::WrongSafePoint => write!(f, "safe point does not match the artifact or state"),
            Self::WrongEntryFrame => write!(f, "first frame is not the optimized call"),
            Self::BadBudget => write!(f, "remaining budget exceeds what the VM granted"),
        }
    }
}

impl std::error::Error for DeoptError {}

impl DeoptState {
    /// Starts a state with no frames.
    pub fn new(reason: DeoptReason, budget: RemainingBudget) -> Self {
        Self {
            reason,
            frames: Vec::new(),
            stack: Vec::new(),
            handlers: Vec::new(),
            budget,
        }
    }

    /// Appends the next-inner frame and its operand values. Sets the
    /// frame's `stack_base` to the current stack height.
    pub fn push_frame(&mut self, materialized: MaterializedFrame) {
        let mut frame = materialized.frame;
        frame.stack_base = self.stack.len();
        self.stack.extend(materialized.operand_stack);
        self.frames.push(frame);
    }

    /// Checks the invariants listed on [`DeoptState`].
    pub fn validate(&self) -> Result<(), DeoptError> {
        if self.frames.is_empty() {
            return Err(DeoptError::NoFrames);
        }
        let mut previous_base = 0;
        for (index, frame) in self.frames.iter().enumerate() {
            if frame.resume_offset >= frame.chunk.code.len() {
                return Err(DeoptError::BadResumeOffset { frame: index });
            }
            let base_ok = frame.stack_base >= previous_base
                && frame.stack_base <= self.stack.len()
                && (index != 0 || frame.stack_base == 0);
            if !base_ok {
                return Err(DeoptError::BadStackBase { frame: index });
            }
            previous_base = frame.stack_base;
            if let Some(callee) = &frame.callee {
                let matches = callee
                    .template()
                    .is_some_and(|template| Arc::ptr_eq(&template.chunk, &frame.chunk));
                if !matches {
                    return Err(DeoptError::CalleeMismatch { frame: index });
                }
            }
        }
        let mut previous_depth = 0;
        for (index, handler) in self.handlers.iter().enumerate() {
            let valid = self.frames.get(handler.frame_depth).is_some_and(|frame| {
                handler.target < frame.chunk.code.len()
                    && handler.scope_depth <= frame.scopes.len()
                    && handler.stack_height <= self.stack.len()
                    && handler.stack_height >= frame.stack_base
                    && handler.frame_depth >= previous_depth
            });
            if !valid {
                return Err(DeoptError::BadHandler { index });
            }
            previous_depth = handler.frame_depth;
        }
        Ok(())
    }
}

impl IrFunction {
    /// Returns the safe-point description at a bytecode offset.
    pub fn deopt_site(&self, bytecode_offset: usize) -> Option<&DeoptSite> {
        self.deopt_sites
            .binary_search_by_key(&bytecode_offset, |site| site.bytecode_offset)
            .ok()
            .map(|index| &self.deopt_sites[index])
    }

    /// Rebuilds the innermost frame at the safe point before the instruction
    /// at `offset`. The VM will execute that instruction next.
    pub fn materialize_frame(
        &self,
        offset: usize,
        env: &RuntimeEnv,
        context: FrameContext,
    ) -> Result<MaterializedFrame, DeoptError> {
        let site = self
            .deopt_site(offset)
            .ok_or(DeoptError::UnknownSite(offset))?;
        let operand_stack = site
            .stack
            .iter()
            .map(|id| env.value(*id).cloned().ok_or(DeoptError::MissingValue(*id)))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(self.assemble(site, offset, operand_stack, env, context))
    }

    /// Rebuilds a frame suspended in the call at `call_offset`, for use as a
    /// caller beneath an inner frame that deoptimized.
    ///
    /// The callee and its arguments are removed from the operand stack, as
    /// the VM does when it enters the callee, and the frame resumes at the
    /// instruction after the call.
    pub fn materialize_caller_frame(
        &self,
        call_offset: usize,
        env: &RuntimeEnv,
        context: FrameContext,
    ) -> Result<MaterializedFrame, DeoptError> {
        let site = self
            .deopt_site(call_offset)
            .ok_or(DeoptError::UnknownSite(call_offset))?;
        let argument_count = self
            .call_argument_count(call_offset)
            .ok_or(DeoptError::NotACall(call_offset))?;
        let kept = site
            .stack
            .len()
            .checked_sub(argument_count + 1)
            .ok_or(DeoptError::NotACall(call_offset))?;
        let operand_stack = site.stack[..kept]
            .iter()
            .map(|id| env.value(*id).cloned().ok_or(DeoptError::MissingValue(*id)))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(self.assemble(site, call_offset + 1, operand_stack, env, context))
    }

    /// The number of arguments of the IR call at `call_offset`, or `None`
    /// when that offset is not a call.
    pub fn call_argument_count(&self, call_offset: usize) -> Option<usize> {
        self.blocks
            .iter()
            .flat_map(|block| &block.insts)
            .find_map(|inst| match &inst.op {
                IrOp::Call { args, .. } if inst.bytecode_offset == call_offset => Some(args.len()),
                _ => None,
            })
    }

    fn assemble(
        &self,
        site: &DeoptSite,
        resume_offset: usize,
        operand_stack: Vec<Value>,
        env: &RuntimeEnv,
        context: FrameContext,
    ) -> MaterializedFrame {
        let scopes = site
            .scopes
            .iter()
            .map(|scope| {
                scope
                    .iter()
                    .map(|slot| match slot {
                        Some(local) => SlotState {
                            value: env.local(*local).cloned(),
                            kind: self.locals.get(local.0 as usize).map(|info| info.kind),
                        },
                        None => SlotState {
                            value: None,
                            kind: None,
                        },
                    })
                    .collect()
            })
            .collect();
        MaterializedFrame {
            frame: FrameState {
                chunk: context.chunk,
                resume_offset,
                scopes,
                stack_base: 0,
                this: context.this,
                arguments: context.arguments,
                callee: context.callee,
                new_target: context.new_target,
                method_without_receiver: context.method_without_receiver,
                mode: context.mode,
            },
            operand_stack,
        }
    }
}
