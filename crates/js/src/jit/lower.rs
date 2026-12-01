//! Lowering from stack bytecode to the baseline IR.
//!
//! The lowerer abstractly interprets the operand stack. Each bytecode basic
//! block becomes one [`IrBlock`](super::IrBlock) whose parameters are the
//! stack slots live on entry; every edge passes the current stack as
//! arguments. Lexical scopes are tracked statically so that
//! `LoadLocal { depth, slot }` resolves to a single [`LocalId`].

use super::deopt::DeoptSite;
use super::ir::{
    BlockId, Constant, Edge, IrBuilder, IrFunction, IrLocal, IrOp, LocalId, Terminator, ValueId,
    VerifyError,
};
use crate::Value;
use crate::ast::VarKind;
use crate::bytecode::{Chunk, FunctionTemplate, Instruction};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;

/// Why a chunk is not valid bytecode for the lowerer.
///
/// These indicate a compiler bug or hand-built chunk, not unsupported
/// JavaScript. They are still reported, never panicked on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MalformedReason {
    /// The chunk has no instructions.
    EmptyChunk,
    /// Execution can run past the last instruction.
    FallsOffEnd,
    /// A jump targets an offset past the end of the chunk.
    JumpOutOfRange {
        /// The invalid target offset.
        target: usize,
    },
    /// An instruction pops more values than the stack holds.
    StackUnderflow,
    /// Two paths reach the same offset with different stack depth or scope
    /// layout.
    InconsistentMerge {
        /// The offset reached inconsistently.
        target: usize,
    },
    /// A constant-pool index is out of range.
    BadConstantIndex(u16),
    /// A binding-name-pool index is out of range.
    BadNameIndex(u16),
    /// A scope instruction ran with no scope entered.
    NoScope,
    /// A slot index exceeds the scope's declared slot count.
    SlotOutOfRange {
        /// The invalid slot.
        slot: u16,
    },
    /// A binding was read, initialized, or assigned before any declaration
    /// of it on this path.
    UndeclaredBinding {
        /// The slot that has no declaration.
        slot: u16,
    },
    /// Lowering produced IR that failed [`IrFunction::verify`]. This is a
    /// lowerer bug.
    InvalidIr(VerifyError),
}

impl fmt::Display for MalformedReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyChunk => write!(f, "chunk has no instructions"),
            Self::FallsOffEnd => write!(f, "execution runs past the end of the chunk"),
            Self::JumpOutOfRange { target } => write!(f, "jump target {target} is out of range"),
            Self::StackUnderflow => write!(f, "operand stack underflow"),
            Self::InconsistentMerge { target } => {
                write!(
                    f,
                    "paths reach offset {target} with different stack or scope state"
                )
            }
            Self::BadConstantIndex(i) => write!(f, "constant index {i} is out of range"),
            Self::BadNameIndex(i) => write!(f, "name index {i} is out of range"),
            Self::NoScope => write!(f, "no lexical scope is entered"),
            Self::SlotOutOfRange { slot } => write!(f, "slot {slot} is out of range"),
            Self::UndeclaredBinding { slot } => write!(f, "slot {slot} is used before declaration"),
            Self::InvalidIr(error) => write!(f, "lowering produced invalid IR: {error}"),
        }
    }
}

/// Why lowering did not produce IR.
///
/// Every variant means "keep executing this chunk in the VM": the chunk is
/// unchanged and still valid for the interpreter tiers. Lowering never
/// partially succeeds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LowerError {
    /// The chunk uses bytecode outside the supported subset (see the
    /// [module docs](super)). This is expected and not an error in the
    /// program.
    Unsupported {
        /// Offset of the first unsupported reachable instruction.
        offset: usize,
        /// The instruction that is not supported.
        instruction: Instruction,
    },
    /// The chunk is not valid bytecode.
    Malformed {
        /// Offset where the problem was detected.
        offset: usize,
        /// What was wrong.
        reason: MalformedReason,
    },
}

impl LowerError {
    /// Offset of the bytecode instruction where lowering stopped.
    pub fn offset(&self) -> usize {
        match self {
            Self::Unsupported { offset, .. } | Self::Malformed { offset, .. } => *offset,
        }
    }

    /// Whether the chunk is merely outside the supported subset (as opposed
    /// to malformed).
    pub fn is_unsupported(&self) -> bool {
        matches!(self, Self::Unsupported { .. })
    }
}

impl fmt::Display for LowerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported {
                offset,
                instruction,
            } => write!(f, "unsupported instruction {instruction:?} at {offset}"),
            Self::Malformed { offset, reason } => {
                write!(f, "malformed bytecode at {offset}: {reason}")
            }
        }
    }
}

impl std::error::Error for LowerError {}

/// Lowers a function template's body, using its name and parameter count.
///
/// See [`lower_chunk`] for the contract.
pub fn lower_function(template: &FunctionTemplate) -> Result<IrFunction, LowerError> {
    lower(&template.chunk, &template.name, template.param_count)
}

/// Lowers a chunk to verified IR, or reports why it cannot.
///
/// The chunk is only read. On `Err` the caller keeps using the chunk in the
/// VM; there is no partial result. Only instructions reachable from offset 0
/// are inspected. A bare chunk carries no function metadata, so the result
/// has an empty name and `param_count` 0; use [`lower_function`] for a
/// function body.
pub fn lower_chunk(chunk: &Chunk) -> Result<IrFunction, LowerError> {
    lower(chunk, "", 0)
}

#[derive(Clone, PartialEq, Eq)]
struct State {
    depth: usize,
    scopes: Vec<Vec<Option<LocalId>>>,
}

struct Lowerer<'a> {
    chunk: &'a Chunk,
    builder: IrBuilder,
    leaders: HashSet<usize>,
    blocks: HashMap<usize, (BlockId, State)>,
    queue: VecDeque<usize>,
    sites: HashMap<usize, LocalId>,
}

fn malformed(offset: usize, reason: MalformedReason) -> LowerError {
    LowerError::Malformed { offset, reason }
}

fn pop(stack: &mut Vec<ValueId>, offset: usize) -> Result<ValueId, LowerError> {
    stack
        .pop()
        .ok_or_else(|| malformed(offset, MalformedReason::StackUnderflow))
}

fn peek(stack: &[ValueId], offset: usize) -> Result<ValueId, LowerError> {
    stack
        .last()
        .copied()
        .ok_or_else(|| malformed(offset, MalformedReason::StackUnderflow))
}

fn lower(chunk: &Chunk, name: &str, param_count: u16) -> Result<IrFunction, LowerError> {
    if chunk.code.is_empty() {
        return Err(malformed(0, MalformedReason::EmptyChunk));
    }
    let mut leaders = HashSet::new();
    for instruction in &chunk.code {
        if let Instruction::Jump(target)
        | Instruction::JumpIfFalse(target)
        | Instruction::JumpIfTrue(target) = instruction
        {
            leaders.insert(*target);
        }
    }
    let mut lowerer = Lowerer {
        chunk,
        builder: IrBuilder::new(name, param_count),
        leaders,
        blocks: HashMap::new(),
        queue: VecDeque::new(),
        sites: HashMap::new(),
    };
    let entry_state = State {
        depth: 0,
        scopes: Vec::new(),
    };
    lowerer.block_for(0, 0, &entry_state)?;
    while let Some(start) = lowerer.queue.pop_front() {
        lowerer.lower_block(start)?;
    }
    lowerer
        .builder
        .finish()
        .map_err(|error| malformed(0, MalformedReason::InvalidIr(error)))
}

impl Lowerer<'_> {
    /// Finds or creates the block starting at `target`, checking that the
    /// incoming state agrees with every earlier predecessor.
    fn block_for(
        &mut self,
        from: usize,
        target: usize,
        state: &State,
    ) -> Result<BlockId, LowerError> {
        if target >= self.chunk.code.len() {
            return Err(malformed(from, MalformedReason::JumpOutOfRange { target }));
        }
        if let Some((id, existing)) = self.blocks.get(&target) {
            if existing != state {
                return Err(malformed(
                    from,
                    MalformedReason::InconsistentMerge { target },
                ));
            }
            return Ok(*id);
        }
        let id = self.builder.new_block(state.depth, target);
        self.blocks.insert(target, (id, state.clone()));
        self.queue.push_back(target);
        Ok(id)
    }

    fn edge(
        &mut self,
        from: usize,
        target: usize,
        stack: &[ValueId],
        scopes: &[Vec<Option<LocalId>>],
    ) -> Result<Edge, LowerError> {
        let state = State {
            depth: stack.len(),
            scopes: scopes.to_vec(),
        };
        Ok(Edge {
            target: self.block_for(from, target, &state)?,
            args: stack.to_vec(),
        })
    }

    fn emit(&mut self, block: BlockId, op: IrOp, offset: usize) -> Option<ValueId> {
        self.builder.push(block, op, offset)
    }

    fn emit_value(&mut self, block: BlockId, op: IrOp, offset: usize) -> ValueId {
        self.emit(block, op, offset)
            .expect("operation defines a result")
    }

    fn local_at(
        scopes: &[Vec<Option<LocalId>>],
        offset: usize,
        depth: u16,
        slot: u16,
        instruction: Instruction,
    ) -> Result<LocalId, LowerError> {
        let Some(level) = scopes.len().checked_sub(1 + usize::from(depth)) else {
            // The binding lives in an environment outside this function's
            // own scopes (enclosing or global); not part of this subset.
            return Err(LowerError::Unsupported {
                offset,
                instruction,
            });
        };
        scopes[level]
            .get(usize::from(slot))
            .ok_or_else(|| malformed(offset, MalformedReason::SlotOutOfRange { slot }))?
            .ok_or_else(|| malformed(offset, MalformedReason::UndeclaredBinding { slot }))
    }

    fn lower_block(&mut self, start: usize) -> Result<(), LowerError> {
        let (block, state) = self.blocks[&start].clone();
        let mut stack: Vec<ValueId> = self.builder.params(block).to_vec();
        let mut scopes = state.scopes;
        let mut pc = start;
        loop {
            if pc != start && self.leaders.contains(&pc) {
                let edge = self.edge(pc, pc, &stack, &scopes)?;
                self.builder.terminate(block, Terminator::Jump(edge));
                return Ok(());
            }
            let instruction = *self
                .chunk
                .code
                .get(pc)
                .ok_or_else(|| malformed(pc, MalformedReason::FallsOffEnd))?;
            // Every reachable instruction is a safe point: nothing has run
            // yet, so the VM can take over here and execute it.
            self.builder.add_deopt_site(DeoptSite {
                bytecode_offset: pc,
                stack: stack.clone(),
                scopes: scopes.clone(),
            });
            match instruction {
                Instruction::Constant(index) => {
                    let value = self
                        .chunk
                        .constants
                        .get(usize::from(index))
                        .ok_or_else(|| malformed(pc, MalformedReason::BadConstantIndex(index)))?;
                    let constant = match value {
                        Value::Undefined => Constant::Undefined,
                        Value::Null => Constant::Null,
                        Value::Boolean(b) => Constant::Boolean(*b),
                        Value::Number(n) => Constant::Number(*n),
                        _ => {
                            return Err(LowerError::Unsupported {
                                offset: pc,
                                instruction,
                            });
                        }
                    };
                    stack.push(self.emit_value(block, IrOp::Constant(constant), pc));
                }
                Instruction::Pop => {
                    pop(&mut stack, pc)?;
                }
                Instruction::Swap => {
                    let top = pop(&mut stack, pc)?;
                    let below = pop(&mut stack, pc)?;
                    stack.push(top);
                    stack.push(below);
                }
                Instruction::Dup => stack.push(peek(&stack, pc)?),
                Instruction::Dup2 => {
                    let length = stack.len();
                    if length < 2 {
                        return Err(malformed(pc, MalformedReason::StackUnderflow));
                    }
                    stack.extend_from_within(length - 2..);
                }
                Instruction::MoveTop(count) => {
                    let count = usize::from(count);
                    if stack.len() <= count {
                        return Err(malformed(pc, MalformedReason::StackUnderflow));
                    }
                    let top = stack.pop().expect("length checked");
                    stack.insert(stack.len() - count, top);
                }
                Instruction::LoadArgument(index) => {
                    stack.push(self.emit_value(block, IrOp::Argument(index), pc));
                }
                Instruction::Unary(op) => {
                    let operand = pop(&mut stack, pc)?;
                    stack.push(self.emit_value(block, IrOp::Unary { op, operand }, pc));
                }
                Instruction::Binary(op) => {
                    use crate::ast::BinaryOperator::{In, InstanceOf};
                    if matches!(op, In | InstanceOf) {
                        return Err(LowerError::Unsupported {
                            offset: pc,
                            instruction,
                        });
                    }
                    let rhs = pop(&mut stack, pc)?;
                    let lhs = pop(&mut stack, pc)?;
                    stack.push(self.emit_value(block, IrOp::Binary { op, lhs, rhs }, pc));
                }
                Instruction::Call(count) => {
                    let mut args = Vec::with_capacity(usize::from(count));
                    for _ in 0..count {
                        args.push(pop(&mut stack, pc)?);
                    }
                    args.reverse();
                    let callee = pop(&mut stack, pc)?;
                    stack.push(self.emit_value(block, IrOp::Call { callee, args }, pc));
                }
                Instruction::EnterScope(slots) => {
                    scopes.push(vec![None; usize::from(slots)]);
                }
                Instruction::ExitScope => {
                    scopes
                        .pop()
                        .ok_or_else(|| malformed(pc, MalformedReason::NoScope))?;
                }
                Instruction::DeclareLocal { slot, kind, name } => {
                    let name = self
                        .chunk
                        .names
                        .get(usize::from(name))
                        .ok_or_else(|| malformed(pc, MalformedReason::BadNameIndex(name)))?
                        .clone();
                    let scope = scopes
                        .last_mut()
                        .ok_or_else(|| malformed(pc, MalformedReason::NoScope))?;
                    let cell = scope
                        .get_mut(usize::from(slot))
                        .ok_or_else(|| malformed(pc, MalformedReason::SlotOutOfRange { slot }))?;
                    let local = match self.sites.get(&pc) {
                        Some(local) => *local,
                        None => {
                            let local = self.builder.new_local(IrLocal {
                                name,
                                kind,
                                declared_at: pc,
                            });
                            self.sites.insert(pc, local);
                            local
                        }
                    };
                    *cell = Some(local);
                    self.emit(block, IrOp::DeclareLocal(local), pc);
                }
                Instruction::LoadLocal { depth, slot, .. } => {
                    let local = Self::local_at(&scopes, pc, depth, slot, instruction)?;
                    stack.push(self.emit_value(block, IrOp::LoadLocal(local), pc));
                }
                Instruction::InitializeLocal { depth, slot, .. } => {
                    let local = Self::local_at(&scopes, pc, depth, slot, instruction)?;
                    let value = pop(&mut stack, pc)?;
                    self.emit(block, IrOp::InitLocal { local, value }, pc);
                }
                Instruction::StoreLocal { depth, slot, .. } => {
                    let local = Self::local_at(&scopes, pc, depth, slot, instruction)?;
                    if self.builder_local_kind(local) == VarKind::Const {
                        // The VM raises the assignment error; keep it there.
                        return Err(LowerError::Unsupported {
                            offset: pc,
                            instruction,
                        });
                    }
                    let value = peek(&stack, pc)?;
                    self.emit(block, IrOp::StoreLocal { local, value }, pc);
                }
                Instruction::Jump(target) => {
                    let edge = self.edge(pc, target, &stack, &scopes)?;
                    self.builder.terminate(block, Terminator::Jump(edge));
                    return Ok(());
                }
                Instruction::JumpIfFalse(target) | Instruction::JumpIfTrue(target) => {
                    let condition = peek(&stack, pc)?;
                    if pc + 1 >= self.chunk.code.len() {
                        return Err(malformed(pc, MalformedReason::FallsOffEnd));
                    }
                    let jumped = self.edge(pc, target, &stack, &scopes)?;
                    let fallthrough = self.edge(pc, pc + 1, &stack, &scopes)?;
                    let (if_true, if_false) = if matches!(instruction, Instruction::JumpIfTrue(_)) {
                        (jumped, fallthrough)
                    } else {
                        (fallthrough, jumped)
                    };
                    self.builder.terminate(
                        block,
                        Terminator::Branch {
                            condition,
                            if_true,
                            if_false,
                        },
                    );
                    return Ok(());
                }
                Instruction::Return => {
                    let value = match stack.pop() {
                        Some(value) => value,
                        None => self.emit_value(block, IrOp::Constant(Constant::Undefined), pc),
                    };
                    self.builder.terminate(block, Terminator::Return(value));
                    return Ok(());
                }
                _ => {
                    return Err(LowerError::Unsupported {
                        offset: pc,
                        instruction,
                    });
                }
            }
            pc += 1;
        }
    }

    fn builder_local_kind(&self, local: LocalId) -> VarKind {
        self.builder.local(local).kind
    }
}
