//! Memory-safe native code emission backend (issue #496).
//!
//! This module compiles a verified [`IrFunction`] into a sealed, immutable
//! code image and runs it. It owns the code's lifetime, refuses to run it
//! after invalidation, and reports everything it cannot do as a structured
//! [`BackendError`] so the caller keeps executing in the VM.
//!
//! ```text
//! IrFunction --NativeBackend::compile--> NativeCode (sealed CodeMemory)
//!      |                                     |  execute(args, fuel)
//!      '-- BackendError -> VM fallback       '-> Exit::Return | Exit::Deopt
//! ```
//!
//! # Target and safety boundary
//!
//! `crates/js` is `#![forbid(unsafe_code)]`, and this module keeps it that
//! way: **it never maps operating-system pages and never jumps into raw
//! machine code.** The only target it can emit for is
//! [`TargetArch::Portable`], a compact register-slot instruction set whose
//! images are decoded and run by safe Rust ([`NativeCode::execute`]).
//! Requesting [`TargetArch::X86_64`] or [`TargetArch::Aarch64`] returns
//! [`BackendError::UnsupportedTarget`] until a reviewed adapter provides real
//! executable pages. [`CodeMemory`] is the seam for that adapter: its state
//! machine ([`MemoryState`]) already models the writable → executable →
//! released lifecycle that `mprotect`/`VirtualProtect` would enforce, and no
//! caller can bypass it. The dependency decision is recorded in
//! `docs/adr/0001-jit-native-backend.md`; no dependency was added.
//!
//! # Code memory lifecycle (W^X)
//!
//! ```text
//! Writable --seal()--> Executable --release()--> Released
//!    |                                              ^
//!    '----------------- release() -----------------'
//! ```
//!
//! - Memory is writable *or* executable, never both. [`CodeMemory::write`]
//!   fails once sealed; [`CodeMemory::code`] fails until sealed.
//! - [`CodeMemory::release`] zeroes the image and is also run on drop, so the
//!   bytes are scrubbed deterministically. Released memory never becomes
//!   executable again.
//! - [`NativeCode::invalidate`] first marks the code invalid (so no new call
//!   starts), then waits for in-flight calls to leave before releasing, so
//!   code is never freed under a running call.
//!
//! # Calling convention
//!
//! One call is `execute(args: &[Value], fuel: u64) -> Result<Exit, BackendError>`.
//!
//! - **JS values.** Arguments are borrowed for the call and cloned into the
//!   frame as needed; the return value is owned by the [`Exit`]. Missing
//!   arguments read as `undefined`, exactly like `IrOp::Argument`. `this` is
//!   not passed because supported IR never reads it.
//! - **Host and script calls.** There are none: [`IrOp::Call`] is rejected at
//!   compile time ([`BackendError::UnsupportedInstruction`]). Compiled code
//!   therefore never calls a host function and never catches, rewrites, or
//!   produces a [`JsError`](crate::JsError).
//! - **Errors.** Native code cannot raise a JavaScript error. Anything that
//!   could (an operator failing, reading an uninitialized binding) is a
//!   deoptimization, and the VM re-runs the call and raises the identical
//!   error with its own location and handlers.
//! - **Deoptimization.** Operators run only on primitive operands, so
//!   compiled code has no observable effect and cannot run user code. A
//!   guard failure, an operator error, an uninitialized read, or exhausted
//!   `fuel` returns [`Exit::Deopt`] naming the bytecode offset and an
//!   [`ExitReason`]. Because nothing observable happened, the VM restarts
//!   the call from the beginning. Mid-call frame reconstruction through
//!   [`DeoptState`](super::DeoptState) is a follow-up and is not needed
//!   while the subset is effect free.
//! - **Budgets.** `fuel` bounds image instructions executed, so loops are
//!   bounded. The VM-visible charge (steps and backward jumps) is counted
//!   separately and reported by [`NativeCode::execute_charged`].
//!
//! # Supported instructions
//!
//! Constants, arguments, locals, unary operators, all binary operators except
//! `in` and `instanceof`, jumps, branches with block arguments, and returns.
//! Everything else is an explicit [`BackendError::UnsupportedInstruction`].

use super::engine::{BackendOutcome, CallRequest, CompiledArtifact, OptimizedBackend};
use super::guard::CodeValidity;
use super::ir::{Constant, IrFunction, IrOp, Terminator, ValueId, VerifyError};
use crate::Value;
use crate::ast::{BinaryOperator, UnaryOperator};
use crate::runtime::{binary, is_truthy, unary};
use std::fmt;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

/// The largest code image, in bytes, the backend will emit. Larger functions
/// fall back to the VM, which bounds memory per function.
pub const MAX_CODE_BYTES: usize = 1 << 20;

/// A code-generation target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetArch {
    /// x86-64 machine code. Not implemented: needs a reviewed adapter for
    /// executable pages.
    X86_64,
    /// AArch64 machine code. Not implemented, for the same reason.
    Aarch64,
    /// The portable image run by safe Rust. Available on every host.
    Portable,
}

impl TargetArch {
    /// The machine-code target matching the host CPU, or
    /// [`TargetArch::Portable`] when the host has no machine-code target.
    pub fn host() -> Self {
        if cfg!(target_arch = "x86_64") {
            Self::X86_64
        } else if cfg!(target_arch = "aarch64") {
            Self::Aarch64
        } else {
            Self::Portable
        }
    }

    /// Whether this crate can emit and run code for the target today.
    pub fn is_supported(self) -> bool {
        self == Self::Portable
    }
}

/// Why the backend could not produce or run code. Every variant means "keep
/// using the VM"; none is a JavaScript error.
#[derive(Debug, Clone, PartialEq)]
pub enum BackendError {
    /// The requested target cannot be emitted for on this build.
    UnsupportedTarget(TargetArch),
    /// The IR uses an operation outside the supported subset.
    UnsupportedInstruction {
        /// Bytecode offset of the instruction.
        offset: usize,
        /// What was rejected.
        what: &'static str,
    },
    /// The image would exceed [`MAX_CODE_BYTES`].
    CodeTooLarge {
        /// Bytes needed.
        needed: usize,
    },
    /// The IR failed verification, so it was not trusted.
    InvalidIr(VerifyError),
    /// A [`CodeMemory`] operation was not allowed in the current state.
    InvalidMemoryState {
        /// The attempted operation.
        operation: &'static str,
        /// The state it was attempted in.
        state: MemoryState,
    },
    /// The code was invalidated; it will never run again.
    Invalidated,
    /// The host could not allocate memory for the image. Nothing was
    /// emitted and nothing ran.
    AllocationFailed {
        /// Bytes requested.
        needed: usize,
    },
    /// The backend's total code-memory budget (see
    /// [`NativeBackend::with_memory_budget`]) has no room for the image.
    OutOfCodeMemory {
        /// Bytes the image needs.
        needed: usize,
        /// Bytes still available under the budget.
        available: usize,
    },
    /// The crate was built without the `native-backend` feature.
    FeatureDisabled,
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedTarget(arch) => write!(f, "unsupported code target {arch:?}"),
            Self::UnsupportedInstruction { offset, what } => {
                write!(f, "unsupported instruction at offset {offset}: {what}")
            }
            Self::CodeTooLarge { needed } => {
                write!(
                    f,
                    "code image needs {needed} bytes, limit is {MAX_CODE_BYTES}"
                )
            }
            Self::InvalidIr(error) => write!(f, "invalid IR: {error}"),
            Self::InvalidMemoryState { operation, state } => {
                write!(f, "cannot {operation} code memory while {state:?}")
            }
            Self::Invalidated => f.write_str("compiled code was invalidated"),
            Self::AllocationFailed { needed } => {
                write!(f, "could not allocate {needed} bytes for code")
            }
            Self::OutOfCodeMemory { needed, available } => write!(
                f,
                "code image needs {needed} bytes but only {available} remain in the code budget"
            ),
            Self::FeatureDisabled => {
                f.write_str("built without the `native-backend` cargo feature")
            }
        }
    }
}

impl std::error::Error for BackendError {}

/// The lifecycle state of a [`CodeMemory`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryState {
    /// Being filled; not executable.
    Writable,
    /// Sealed; readable by the executor, never writable again.
    Executable,
    /// Scrubbed and permanently unusable.
    Released,
}

/// A buffer of emitted code with an enforced write-xor-execute lifecycle.
/// See the [module docs](self) for the state diagram.
#[derive(Debug)]
pub struct CodeMemory {
    bytes: Vec<u8>,
    state: MemoryState,
}

impl CodeMemory {
    /// Creates empty writable memory.
    pub fn new() -> Self {
        Self {
            bytes: Vec::new(),
            state: MemoryState::Writable,
        }
    }

    /// The current lifecycle state.
    pub fn state(&self) -> MemoryState {
        self.state
    }

    /// Number of bytes written.
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Whether nothing has been written.
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Appends `data`. Fails unless the memory is [`MemoryState::Writable`]
    /// or if the image would exceed [`MAX_CODE_BYTES`].
    pub fn write(&mut self, data: &[u8]) -> Result<(), BackendError> {
        self.require(MemoryState::Writable, "write")?;
        let needed = self.bytes.len() + data.len();
        if needed > MAX_CODE_BYTES {
            return Err(BackendError::CodeTooLarge { needed });
        }
        self.bytes
            .try_reserve(data.len())
            .map_err(|_| BackendError::AllocationFailed { needed })?;
        self.bytes.extend_from_slice(data);
        Ok(())
    }

    /// Overwrites four bytes at `at` (used to patch branch targets before
    /// sealing). Fails unless writable or if `at` is out of range.
    fn patch_u32(&mut self, at: usize, value: u32) -> Result<(), BackendError> {
        self.require(MemoryState::Writable, "patch")?;
        let slot = self.bytes.get_mut(at..at + 4);
        slot.expect("patch offset was recorded by the emitter")
            .copy_from_slice(&value.to_le_bytes());
        Ok(())
    }

    /// Makes the image executable and read-only. Writable → Executable only.
    pub fn seal(&mut self) -> Result<(), BackendError> {
        self.require(MemoryState::Writable, "seal")?;
        self.state = MemoryState::Executable;
        Ok(())
    }

    /// The sealed image. Fails unless [`MemoryState::Executable`].
    pub fn code(&self) -> Result<&[u8], BackendError> {
        self.require(MemoryState::Executable, "execute")?;
        Ok(&self.bytes)
    }

    /// Zeroes and frees the image. Idempotent; the memory is never usable
    /// again.
    pub fn release(&mut self) {
        self.bytes.fill(0);
        self.bytes = Vec::new();
        self.state = MemoryState::Released;
    }

    fn require(&self, wanted: MemoryState, operation: &'static str) -> Result<(), BackendError> {
        if self.state == wanted {
            Ok(())
        } else {
            Err(BackendError::InvalidMemoryState {
                operation,
                state: self.state,
            })
        }
    }
}

impl Default for CodeMemory {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for CodeMemory {
    fn drop(&mut self) {
        self.release();
    }
}

/// The most VM work one compiled call may charge. See
/// [`NativeCode::execute_charged`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// Most bytecode steps the call may charge.
    pub steps: u64,
    /// Most backward jumps the call may charge.
    pub loop_iterations: u64,
}

impl Budget {
    /// No limit.
    pub const UNLIMITED: Self = Self {
        steps: u64::MAX,
        loop_iterations: u64::MAX,
    };
}

/// What the VM would have charged for the work compiled code did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Charge {
    /// Bytecode instructions executed.
    pub steps: u64,
    /// Backward jumps taken.
    pub loop_iterations: u64,
}

/// Why compiled code handed the call back to the VM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitReason {
    /// An operator received an object, array, or function. Applying it could
    /// run user code, which compiled code never does.
    NonPrimitiveOperand,
    /// A binding was read before initialization; the VM raises the error.
    UninitializedLocal,
    /// An operator reported an error; the VM raises it.
    OperatorError,
    /// The instruction `fuel` ran out.
    FuelExhausted,
    /// The call would charge more steps or loop iterations than its
    /// [`Budget`]. The VM re-runs it and raises the exact limit error.
    BudgetExhausted,
    /// The image was malformed. Sealed images are immutable and produced by
    /// this module, so this indicates a backend bug and is never silently
    /// ignored.
    CorruptImage,
}

/// How one compiled call ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Exit {
    /// The function returned this value. No error is possible here.
    Return(Value),
    /// The call must be re-run by the VM from its start; nothing observable
    /// happened. See the calling convention in the [module docs](self).
    Deopt {
        /// The bytecode offset of the instruction that triggered the exit.
        bytecode_offset: usize,
        /// Why.
        reason: ExitReason,
    },
}

// ---------------------------------------------------------------- encoding

mod op {
    pub const UNDEFINED: u8 = 0;
    pub const NULL: u8 = 1;
    pub const BOOL: u8 = 2;
    pub const NUMBER: u8 = 3;
    pub const ARG: u8 = 4;
    pub const LOAD_LOCAL: u8 = 5;
    pub const DECLARE_LOCAL: u8 = 6;
    pub const SET_LOCAL: u8 = 7; // InitLocal and StoreLocal
    pub const UNARY: u8 = 8;
    pub const BINARY: u8 = 9;
    pub const JUMP: u8 = 10;
    pub const BRANCH: u8 = 11;
    pub const RETURN: u8 = 12;
    /// Charges a block's VM steps on entry: `steps: u32`.
    pub const COST: u8 = 13;
}

const UNARY_OPS: [UnaryOperator; 6] = [
    UnaryOperator::Negate,
    UnaryOperator::Not,
    UnaryOperator::BitwiseNot,
    UnaryOperator::Plus,
    UnaryOperator::Typeof,
    UnaryOperator::Void,
];

const BINARY_OPS: [BinaryOperator; 20] = [
    BinaryOperator::Add,
    BinaryOperator::Subtract,
    BinaryOperator::Multiply,
    BinaryOperator::Divide,
    BinaryOperator::Remainder,
    BinaryOperator::BitwiseAnd,
    BinaryOperator::BitwiseOr,
    BinaryOperator::BitwiseXor,
    BinaryOperator::LeftShift,
    BinaryOperator::SignedRightShift,
    BinaryOperator::UnsignedRightShift,
    BinaryOperator::Less,
    BinaryOperator::LessEqual,
    BinaryOperator::Greater,
    BinaryOperator::GreaterEqual,
    BinaryOperator::Equal,
    BinaryOperator::NotEqual,
    BinaryOperator::StrictEqual,
    BinaryOperator::StrictNotEqual,
    BinaryOperator::Exponent,
];

/// Emits into [`CodeMemory`], tracking branch fixups and the safe-point map.
struct Emitter {
    memory: CodeMemory,
    /// Image position of each emitted instruction and its bytecode offset.
    safe_points: Vec<(u32, usize)>,
    /// `(patch position, target block)` pairs resolved at the end.
    fixups: Vec<(usize, u32)>,
}

impl Emitter {
    fn byte(&mut self, value: u8) -> Result<(), BackendError> {
        self.memory.write(&[value])
    }

    fn word(&mut self, value: u32) -> Result<(), BackendError> {
        self.memory.write(&value.to_le_bytes())
    }

    fn start(&mut self, opcode: u8, bytecode_offset: usize) -> Result<(), BackendError> {
        self.safe_points
            .push((self.memory.len() as u32, bytecode_offset));
        self.byte(opcode)
    }

    /// An edge: target pc (patched later), then source/destination pairs.
    fn edge(&mut self, target: u32, from: &[ValueId], to: &[ValueId]) -> Result<(), BackendError> {
        self.fixups.push((self.memory.len(), target));
        self.word(0)?;
        self.word(from.len() as u32)?;
        for (source, destination) in from.iter().zip(to) {
            self.word(source.0)?;
            self.word(destination.0)?;
        }
        Ok(())
    }
}

fn unsupported(offset: usize, what: &'static str) -> BackendError {
    BackendError::UnsupportedInstruction { offset, what }
}

/// The VM steps charged for running block `index` to its end, and the
/// bytecode offset of its last instruction.
///
/// The VM charges one step per bytecode instruction. A block covers the
/// reachable instructions from its start up to the next block's start, and
/// `deopt_sites` has one entry for each of them (including ones lowering
/// folded away, such as `Pop`), so counting sites is exactly the VM's charge.
fn block_charge(function: &IrFunction, index: usize) -> (usize, usize) {
    let start = function.blocks[index].start_offset;
    let end = function
        .blocks
        .iter()
        .map(|block| block.start_offset)
        .filter(|offset| *offset > start)
        .min()
        .unwrap_or(usize::MAX);
    let mut steps = 0;
    let mut last = start;
    for site in &function.deopt_sites {
        if (start..end).contains(&site.bytecode_offset) {
            steps += 1;
            last = last.max(site.bytecode_offset);
        }
    }
    (steps, last)
}

fn emit(function: &IrFunction) -> Result<(CodeMemory, Vec<(u32, usize)>), BackendError> {
    function.verify().map_err(BackendError::InvalidIr)?;
    let mut e = Emitter {
        memory: CodeMemory::new(),
        safe_points: Vec::new(),
        fixups: Vec::new(),
    };
    let mut block_pc = vec![0u32; function.blocks.len()];
    // The entry block is emitted first so execution starts at pc 0.
    let order = std::iter::once(function.entry.0 as usize)
        .chain((0..function.blocks.len()).filter(|index| *index != function.entry.0 as usize));
    for index in order {
        let block = &function.blocks[index];
        block_pc[index] = e.memory.len() as u32;
        let (steps, last_offset) = block_charge(function, index);
        e.start(op::COST, block.start_offset)?;
        e.word(u32::try_from(steps).map_err(|_| BackendError::CodeTooLarge { needed: steps })?)?;
        for inst in &block.insts {
            let at = inst.bytecode_offset;
            let dst = inst.result.map_or(0, |value| value.0);
            match &inst.op {
                IrOp::Constant(Constant::Undefined) => {
                    e.start(op::UNDEFINED, at)?;
                    e.word(dst)?;
                }
                IrOp::Constant(Constant::Null) => {
                    e.start(op::NULL, at)?;
                    e.word(dst)?;
                }
                IrOp::Constant(Constant::Boolean(flag)) => {
                    e.start(op::BOOL, at)?;
                    e.word(dst)?;
                    e.byte(u8::from(*flag))?;
                }
                IrOp::Constant(Constant::Number(number)) => {
                    e.start(op::NUMBER, at)?;
                    e.word(dst)?;
                    e.memory.write(&number.to_bits().to_le_bytes())?;
                }
                IrOp::Argument(index) => {
                    e.start(op::ARG, at)?;
                    e.word(dst)?;
                    e.word(u32::from(*index))?;
                }
                IrOp::LoadLocal(local) => {
                    e.start(op::LOAD_LOCAL, at)?;
                    e.word(dst)?;
                    e.word(local.0)?;
                }
                IrOp::DeclareLocal(local) => {
                    e.start(op::DECLARE_LOCAL, at)?;
                    e.word(local.0)?;
                }
                IrOp::InitLocal { local, value } | IrOp::StoreLocal { local, value } => {
                    e.start(op::SET_LOCAL, at)?;
                    e.word(local.0)?;
                    e.word(value.0)?;
                }
                IrOp::Unary {
                    op: operator,
                    operand,
                } => {
                    e.start(op::UNARY, at)?;
                    e.word(dst)?;
                    e.byte(UNARY_OPS.iter().position(|o| o == operator).unwrap_or(0) as u8)?;
                    e.word(operand.0)?;
                }
                IrOp::Binary {
                    op: operator,
                    lhs,
                    rhs,
                } => {
                    let Some(code) = BINARY_OPS.iter().position(|o| o == operator) else {
                        return Err(unsupported(at, "`in` / `instanceof` can run user code"));
                    };
                    e.start(op::BINARY, at)?;
                    e.word(dst)?;
                    e.byte(code as u8)?;
                    e.word(lhs.0)?;
                    e.word(rhs.0)?;
                }
                IrOp::Call { .. } => {
                    return Err(unsupported(at, "calls cross the VM/host boundary"));
                }
            }
        }
        let params = |target: u32| &function.blocks[target as usize].params;
        match &block.terminator {
            Terminator::Jump(edge) => {
                e.start(op::JUMP, block.start_offset)?;
                // The VM charges one loop iteration for a jump that goes
                // backward: its target is at or before the jump itself.
                let backward = function.blocks[edge.target.0 as usize].start_offset <= last_offset;
                e.byte(u8::from(backward))?;
                e.edge(edge.target.0, &edge.args, params(edge.target.0))?;
            }
            Terminator::Branch {
                condition,
                if_true,
                if_false,
            } => {
                e.start(op::BRANCH, block.start_offset)?;
                e.word(condition.0)?;
                e.edge(if_true.target.0, &if_true.args, params(if_true.target.0))?;
                e.edge(if_false.target.0, &if_false.args, params(if_false.target.0))?;
            }
            Terminator::Return(value) => {
                e.start(op::RETURN, block.start_offset)?;
                e.word(value.0)?;
            }
        }
    }
    for (position, target) in std::mem::take(&mut e.fixups) {
        e.memory.patch_u32(position, block_pc[target as usize])?;
    }
    e.memory.seal()?;
    Ok((e.memory, e.safe_points))
}

// --------------------------------------------------------------- execution

/// Reads little-endian operands from a sealed image.
struct Reader<'a> {
    code: &'a [u8],
    pc: usize,
}

impl Reader<'_> {
    fn bytes<const N: usize>(&mut self) -> Option<[u8; N]> {
        let slice = self.code.get(self.pc..self.pc.checked_add(N)?)?;
        self.pc += N;
        slice.try_into().ok()
    }
    fn byte(&mut self) -> Option<u8> {
        self.bytes::<1>().map(|b| b[0])
    }
    fn word(&mut self) -> Option<u32> {
        self.bytes().map(u32::from_le_bytes)
    }
}

fn is_primitive(value: &Value) -> bool {
    !matches!(
        value,
        Value::Function(_) | Value::Object(_) | Value::Array(_)
    )
}

/// Compiled code for one function. See the [module docs](self).
#[derive(Debug)]
pub struct NativeCode {
    name: String,
    target: TargetArch,
    memory: RwLock<CodeMemory>,
    safe_points: Vec<(u32, usize)>,
    slot_count: usize,
    local_count: usize,
    validity: CodeValidity,
    /// Bytes held under the backend's memory budget.
    reservation: Option<Reservation>,
}

impl NativeCode {
    /// The function's name, for diagnostics.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The target the image was emitted for.
    pub fn target(&self) -> TargetArch {
        self.target
    }

    /// Image size in bytes, or 0 once released.
    pub fn code_len(&self) -> usize {
        self.memory
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// Whether the code may still run.
    pub fn is_valid(&self) -> bool {
        self.validity.is_valid()
    }

    /// Permanently retires the code. New calls fail with
    /// [`BackendError::Invalidated`] immediately; this then waits for calls
    /// already running to finish and scrubs the image. Idempotent.
    pub fn invalidate(&self) {
        self.validity.invalidate();
        self.memory
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .release();
        if let Some(reservation) = &self.reservation {
            reservation.give_back();
        }
    }

    fn bytecode_offset(&self, pc: usize) -> usize {
        let index = self
            .safe_points
            .partition_point(|(start, _)| *start as usize <= pc);
        index
            .checked_sub(1)
            .map_or(0, |found| self.safe_points[found].1)
    }

    /// Runs the function once. See the calling convention in the
    /// [module docs](self).
    ///
    /// Returns [`BackendError::Invalidated`] without running anything if the
    /// code (or the [`CodeValidity`] it was compiled with) was invalidated.
    pub fn execute(&self, args: &[Value], fuel: u64) -> Result<Exit, BackendError> {
        self.execute_charged(args, fuel, Budget::UNLIMITED)
            .map(|(exit, _)| exit)
    }

    /// Like [`NativeCode::execute`], but also reports what the VM would have
    /// charged for the same call and refuses to charge more than `budget`.
    ///
    /// The charge counts VM bytecode steps and backward jumps, not image
    /// instructions (that is `fuel`). On [`Exit::Return`] it is exactly what
    /// the VM's baseline execution charges for the same arguments. On
    /// [`Exit::Deopt`] it is only the work done before the exit; the VM
    /// re-runs the whole call and charges for it itself, so the caller must
    /// not apply it. Running past `budget` exits with
    /// [`ExitReason::BudgetExhausted`] instead of overdrawing.
    pub fn execute_charged(
        &self,
        args: &[Value],
        fuel: u64,
        budget: Budget,
    ) -> Result<(Exit, Charge), BackendError> {
        // Hold the read lock for the whole call so invalidation cannot free
        // the image underneath it.
        let memory = self.memory.read().unwrap_or_else(PoisonError::into_inner);
        if !self.validity.is_valid() {
            return Err(BackendError::Invalidated);
        }
        let code = memory.code()?;
        let mut charge = Charge::default();
        let exit = self.run(code, args, fuel, budget, &mut charge);
        Ok((exit, charge))
    }

    fn run(
        &self,
        code: &[u8],
        args: &[Value],
        mut fuel: u64,
        budget: Budget,
        charge: &mut Charge,
    ) -> Exit {
        let mut slots = vec![Value::Undefined; self.slot_count];
        let mut locals: Vec<Option<Value>> = vec![None; self.local_count];
        let mut reader = Reader { code, pc: 0 };
        macro_rules! need {
            ($value:expr, $at:expr) => {
                match $value {
                    Some(value) => value,
                    None => return self.exit($at, ExitReason::CorruptImage),
                }
            };
        }
        loop {
            let at = reader.pc;
            if fuel == 0 {
                return self.exit(at, ExitReason::FuelExhausted);
            }
            fuel -= 1;
            let opcode = need!(reader.byte(), at);
            match opcode {
                op::UNDEFINED | op::NULL | op::BOOL | op::NUMBER => {
                    let dst = need!(reader.word(), at) as usize;
                    let value = match opcode {
                        op::UNDEFINED => Value::Undefined,
                        op::NULL => Value::Null,
                        op::BOOL => Value::Boolean(need!(reader.byte(), at) != 0),
                        _ => Value::Number(f64::from_bits(u64::from_le_bytes(need!(
                            reader.bytes::<8>(),
                            at
                        )))),
                    };
                    *need!(slots.get_mut(dst), at) = value;
                }
                op::ARG => {
                    let dst = need!(reader.word(), at) as usize;
                    let index = need!(reader.word(), at) as usize;
                    *need!(slots.get_mut(dst), at) =
                        args.get(index).cloned().unwrap_or(Value::Undefined);
                }
                op::LOAD_LOCAL => {
                    let dst = need!(reader.word(), at) as usize;
                    let local = need!(reader.word(), at) as usize;
                    match need!(locals.get(local), at) {
                        Some(value) => *need!(slots.get_mut(dst), at) = value.clone(),
                        None => return self.exit(at, ExitReason::UninitializedLocal),
                    }
                }
                op::DECLARE_LOCAL => {
                    let local = need!(reader.word(), at) as usize;
                    *need!(locals.get_mut(local), at) = None;
                }
                op::SET_LOCAL => {
                    let local = need!(reader.word(), at) as usize;
                    let source = need!(reader.word(), at) as usize;
                    let value = need!(slots.get(source), at).clone();
                    *need!(locals.get_mut(local), at) = Some(value);
                }
                op::UNARY => {
                    let dst = need!(reader.word(), at) as usize;
                    let operator = *need!(UNARY_OPS.get(need!(reader.byte(), at) as usize), at);
                    let source = need!(reader.word(), at) as usize;
                    let operand = need!(slots.get(source), at);
                    if !is_primitive(operand) {
                        return self.exit(at, ExitReason::NonPrimitiveOperand);
                    }
                    let result = unary(operator, operand);
                    *need!(slots.get_mut(dst), at) = result;
                }
                op::BINARY => {
                    let dst = need!(reader.word(), at) as usize;
                    let operator = *need!(BINARY_OPS.get(need!(reader.byte(), at) as usize), at);
                    let lhs = need!(reader.word(), at) as usize;
                    let rhs = need!(reader.word(), at) as usize;
                    let (left, right) = (need!(slots.get(lhs), at), need!(slots.get(rhs), at));
                    if !is_primitive(left) || !is_primitive(right) {
                        return self.exit(at, ExitReason::NonPrimitiveOperand);
                    }
                    match binary(operator, left, right) {
                        Ok(result) => *need!(slots.get_mut(dst), at) = result,
                        Err(_) => return self.exit(at, ExitReason::OperatorError),
                    }
                }
                op::COST => {
                    let steps = u64::from(need!(reader.word(), at));
                    charge.steps = charge.steps.saturating_add(steps);
                    if charge.steps > budget.steps {
                        return self.exit(at, ExitReason::BudgetExhausted);
                    }
                }
                op::JUMP => {
                    if need!(reader.byte(), at) != 0 {
                        charge.loop_iterations += 1;
                        if charge.loop_iterations > budget.loop_iterations {
                            return self.exit(at, ExitReason::BudgetExhausted);
                        }
                    }
                    if !Self::take_edge(&mut reader, &mut slots) {
                        return self.exit(at, ExitReason::CorruptImage);
                    }
                }
                op::BRANCH => {
                    let condition = need!(reader.word(), at) as usize;
                    let truthy = is_truthy(need!(slots.get(condition), at));
                    let taken = if truthy {
                        Self::take_edge(&mut reader, &mut slots)
                    } else {
                        // Skip the `if_true` edge, then take `if_false`.
                        Self::skip_edge(&mut reader) && Self::take_edge(&mut reader, &mut slots)
                    };
                    if !taken {
                        return self.exit(at, ExitReason::CorruptImage);
                    }
                }
                op::RETURN => {
                    let source = need!(reader.word(), at) as usize;
                    return Exit::Return(need!(slots.get(source), at).clone());
                }
                _ => return self.exit(at, ExitReason::CorruptImage),
            }
        }
    }

    fn exit(&self, pc: usize, reason: ExitReason) -> Exit {
        Exit::Deopt {
            bytecode_offset: self.bytecode_offset(pc),
            reason,
        }
    }

    /// Reads an edge, performs its parallel block-argument move, and jumps.
    fn take_edge(reader: &mut Reader<'_>, slots: &mut [Value]) -> bool {
        let Some((target, pairs)) = Self::read_edge(reader) else {
            return false;
        };
        // Read every source before writing any destination: arguments may
        // permute the parameters (a loop swapping two values).
        let Some(values) = pairs
            .iter()
            .map(|(source, _)| slots.get(*source as usize).cloned())
            .collect::<Option<Vec<_>>>()
        else {
            return false;
        };
        for ((_, destination), value) in pairs.iter().zip(values) {
            match slots.get_mut(*destination as usize) {
                Some(slot) => *slot = value,
                None => return false,
            }
        }
        reader.pc = target as usize;
        true
    }

    fn skip_edge(reader: &mut Reader<'_>) -> bool {
        Self::read_edge(reader).is_some()
    }

    #[allow(clippy::type_complexity)]
    fn read_edge(reader: &mut Reader<'_>) -> Option<(u32, Vec<(u32, u32)>)> {
        let target = reader.word()?;
        let count = reader.word()? as usize;
        // Each pair is 8 bytes; reject counts the image cannot hold before
        // allocating.
        if count > reader.code.len() / 8 {
            return None;
        }
        let mut pairs = Vec::with_capacity(count);
        for _ in 0..count {
            pairs.push((reader.word()?, reader.word()?));
        }
        Some((target, pairs))
    }
}

/// Bytes of code memory a backend may hold at once, shared by its clones.
#[derive(Debug)]
struct CodePool {
    remaining: AtomicUsize,
}

impl CodePool {
    fn reserve(self: &Arc<Self>, needed: usize) -> Result<Reservation, BackendError> {
        let mut available = self.remaining.load(Ordering::Acquire);
        loop {
            if needed > available {
                return Err(BackendError::OutOfCodeMemory { needed, available });
            }
            match self.remaining.compare_exchange_weak(
                available,
                available - needed,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Ok(Reservation {
                        pool: Arc::clone(self),
                        held: AtomicUsize::new(needed),
                    });
                }
                Err(now) => available = now,
            }
        }
    }
}

/// Bytes taken from a [`CodePool`]; returned exactly once, on release or
/// drop, whichever comes first.
#[derive(Debug)]
struct Reservation {
    pool: Arc<CodePool>,
    held: AtomicUsize,
}

impl Reservation {
    fn give_back(&self) {
        let held = self.held.swap(0, Ordering::AcqRel);
        self.pool.remaining.fetch_add(held, Ordering::AcqRel);
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.give_back();
    }
}

/// Counters describing what a [`NativeBackend`] did, for tests and for
/// diagnosing why native execution is not happening. Retrieve with
/// [`NativeBackend::stats`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NativeStats {
    /// Artifacts compiled to code images.
    pub compiled: u64,
    /// Artifacts the backend could not compile; each runs in the VM for
    /// good. See [`NativeStats::last_failure`].
    pub compile_failures: u64,
    /// Calls that ran in compiled code and returned.
    pub completed: u64,
    /// Calls handed back to the VM because compiled code left early (an
    /// object operand, an operator error, an uninitialized binding, or a
    /// budget that would have been overdrawn).
    pub deopted: u64,
    /// Calls declined without running: no image, or invalidated code.
    pub declined: u64,
    /// The most recent reason a function could not be compiled.
    pub last_failure: Option<BackendError>,
}

#[derive(Debug, Default)]
struct Counters {
    compiled: AtomicU64,
    compile_failures: AtomicU64,
    completed: AtomicU64,
    deopted: AtomicU64,
    declined: AtomicU64,
    last_failure: Mutex<Option<BackendError>>,
}

/// What a [`NativeBackend`] keeps in a [`CompiledArtifact`]: the image, or
/// the reason there is none (so a function that cannot compile is not retried
/// on every call).
type Payload = Result<NativeCode, BackendError>;

/// Compiles IR for one [`TargetArch`] and adapts it to the VM's
/// [`OptimizedBackend`] seam.
///
/// # Production execution
///
/// Attach it with [`JitEngine::with_backend`](super::JitEngine::with_backend)
/// (or let [`select_backend`](super::select_backend) choose). For each hot
/// function the engine lowers, the backend compiles on the first call and
/// keeps the [`NativeCode`] **inside the [`CompiledArtifact`]**, so the code
/// lives exactly as long as the artifact: dropping or invalidating the
/// artifact (see `docs/jit-vm-integration.md`) drops the image, which scrubs
/// it and returns its bytes to the memory budget. Nothing can outlive or be
/// looked up after its function.
///
/// Per call, [`OptimizedBackend::run`]:
///
/// 1. declines if the artifact is invalid or has no image;
/// 2. runs the image with the VM's step and loop budgets, which it charges
///    exactly (see [`NativeCode::execute_charged`]);
/// 3. returns [`BackendOutcome::Completed`] with the value on success;
/// 4. otherwise **declines**. Compiled code has no observable effects, so any
///    early exit (a guard, an operator error, a budget that would have been
///    overdrawn) leaves the VM to re-run the call from the start and raise
///    the identical error or limit itself. Thrown values, host callbacks, and
///    errors therefore never pass through native code.
///
/// # Fallback
///
/// [`NativeBackend::compile`] returns a [`BackendError`] for an unsupported
/// instruction, target, an allocation failure, or an exhausted memory budget;
/// the caller keeps running the VM.
///
/// # Thread safety
///
/// The backend is `Send + Sync` and cheap to clone; clones share one memory
/// budget and one set of [`NativeStats`]. Images are immutable once sealed,
/// and invalidation waits for running calls (see [`NativeCode::invalidate`]).
#[derive(Debug, Clone)]
pub struct NativeBackend {
    target: TargetArch,
    pool: Arc<CodePool>,
    counters: Arc<Counters>,
}

impl NativeBackend {
    /// Creates a backend for `target`, or
    /// [`BackendError::UnsupportedTarget`] if it cannot emit for it.
    ///
    /// Without the `native-backend` cargo feature this always returns
    /// [`BackendError::FeatureDisabled`].
    pub fn new(target: TargetArch) -> Result<Self, BackendError> {
        if !cfg!(feature = "native-backend") {
            return Err(BackendError::FeatureDisabled);
        }
        if target.is_supported() {
            Ok(Self {
                target,
                pool: Arc::new(CodePool {
                    remaining: AtomicUsize::new(usize::MAX),
                }),
                counters: Arc::new(Counters::default()),
            })
        } else {
            Err(BackendError::UnsupportedTarget(target))
        }
    }

    /// Limits the total bytes of code this backend (and its clones) holds at
    /// once. A function whose image does not fit fails to compile with
    /// [`BackendError::OutOfCodeMemory`] and runs in the VM; bytes return to
    /// the budget when its code is dropped. Call before compiling anything.
    #[must_use]
    pub fn with_memory_budget(mut self, bytes: usize) -> Self {
        self.pool = Arc::new(CodePool {
            remaining: AtomicUsize::new(bytes),
        });
        self
    }

    /// The target this backend emits for.
    pub fn target(&self) -> TargetArch {
        self.target
    }

    /// Bytes still available under the memory budget (`usize::MAX` when
    /// unlimited).
    pub fn memory_available(&self) -> usize {
        self.pool.remaining.load(Ordering::Acquire)
    }

    /// A snapshot of what the backend has done.
    pub fn stats(&self) -> NativeStats {
        let c = &self.counters;
        NativeStats {
            compiled: c.compiled.load(Ordering::Relaxed),
            compile_failures: c.compile_failures.load(Ordering::Relaxed),
            completed: c.completed.load(Ordering::Relaxed),
            deopted: c.deopted.load(Ordering::Relaxed),
            declined: c.declined.load(Ordering::Relaxed),
            last_failure: c
                .last_failure
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        }
    }

    /// Compiles `function`. The code stops running when `validity` is
    /// invalidated or [`NativeCode::invalidate`] is called.
    pub fn compile(
        &self,
        function: &IrFunction,
        validity: CodeValidity,
    ) -> Result<NativeCode, BackendError> {
        let (memory, safe_points) = emit(function)?;
        let reservation = self.pool.reserve(memory.len())?;
        Ok(NativeCode {
            name: function.name.clone(),
            target: self.target,
            memory: RwLock::new(memory),
            safe_points,
            slot_count: function.value_count as usize,
            local_count: function.locals.len(),
            validity,
            reservation: Some(reservation),
        })
    }

    /// Compiles a cached artifact, sharing its validity flag so engine
    /// invalidation also stops the native code.
    pub fn compile_artifact(
        &self,
        artifact: &CompiledArtifact,
    ) -> Result<NativeCode, BackendError> {
        self.compile(&artifact.ir, artifact.validity.clone())
    }
}

impl OptimizedBackend for NativeBackend {
    fn run(&self, artifact: &CompiledArtifact, request: &CallRequest<'_>) -> BackendOutcome {
        let counters = &self.counters;
        let decline = || {
            counters.declined.fetch_add(1, Ordering::Relaxed);
            BackendOutcome::Declined
        };
        if !artifact.validity.is_valid() {
            return decline();
        }
        let payload = artifact.backend_data.get_or_init(|| {
            let built: Payload = self.compile_artifact(artifact);
            match &built {
                Ok(_) => {
                    counters.compiled.fetch_add(1, Ordering::Relaxed);
                }
                Err(error) => {
                    log::debug!("`{}` stays in the VM: {error}", artifact.ir.name);
                    *counters
                        .last_failure
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) = Some(error.clone());
                    counters.compile_failures.fetch_add(1, Ordering::Relaxed);
                }
            }
            built
        });
        let Some(Ok(code)) = payload.map(|payload: &Payload| payload.as_ref()) else {
            return decline();
        };
        // Every image instruction belongs to a block that charges at least
        // one step, so this bounds the image work without changing results.
        let fuel = request.steps_available.saturating_mul(3).saturating_add(16);
        let budget = Budget {
            steps: request.steps_available,
            loop_iterations: request.loop_iterations_available,
        };
        match code.execute_charged(request.arguments, fuel, budget) {
            Ok((Exit::Return(value), charge)) => {
                counters.completed.fetch_add(1, Ordering::Relaxed);
                BackendOutcome::Completed {
                    result: Ok(value),
                    steps: charge.steps,
                    loop_iterations: charge.loop_iterations,
                }
            }
            Ok((Exit::Deopt { reason, .. }, _)) => {
                log::debug!("native `{}` handed back to the VM: {reason:?}", code.name());
                counters.deopted.fetch_add(1, Ordering::Relaxed);
                BackendOutcome::Declined
            }
            Err(_) => decline(),
        }
    }
}
