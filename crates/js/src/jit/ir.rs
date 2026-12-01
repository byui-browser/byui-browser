//! IR data types, builder, verifier, and text form.

use super::deopt::DeoptSite;
use crate::ast::{BinaryOperator, UnaryOperator, VarKind};
use std::fmt;

/// Identifies one SSA value within an [`IrFunction`].
///
/// Each id is defined exactly once, either as a block parameter or as the
/// result of one [`IrInst`], and ids are dense: they run from 0 to
/// [`IrFunction::value_count`] exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ValueId(pub u32);

/// Identifies a basic block by its index in [`IrFunction::blocks`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BlockId(pub u32);

/// Identifies a mutable lexical binding by its index in
/// [`IrFunction::locals`].
///
/// Unlike [`ValueId`], a local may be written many times. Each distinct
/// bytecode declaration site gets its own id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LocalId(pub u32);

/// A primitive constant the first IR subset can name directly.
///
/// Strings and heap values are intentionally absent: they need ownership
/// rules that the guard and deoptimization work defines later.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Constant {
    /// `undefined`.
    Undefined,
    /// `null`.
    Null,
    /// A boolean.
    Boolean(bool),
    /// A double-precision number, kept bit-exact (including `-0` and `NaN`).
    Number(f64),
}

/// The operation performed by one [`IrInst`].
#[derive(Debug, Clone, PartialEq)]
pub enum IrOp {
    /// Produces a constant. Pure.
    Constant(Constant),
    /// Produces the call argument at this position, or `undefined` when the
    /// caller passed fewer. Pure.
    Argument(u16),
    /// Reads a local. The VM raises a runtime error when the binding is not
    /// initialized yet, so this may fail; backends must guard or deoptimize.
    LoadLocal(LocalId),
    /// Puts a local into the uninitialized (temporal dead zone) state. No
    /// result.
    ///
    /// Lowering emits this where the bytecode declares the binding, which
    /// runs again each time a loop body re-enters its scope, so every
    /// iteration starts from a fresh, uninitialized binding.
    DeclareLocal(LocalId),
    /// Initializes a local (`let`/`const`/`var` declaration). No result.
    InitLocal {
        /// The binding being initialized.
        local: LocalId,
        /// The value stored.
        value: ValueId,
    },
    /// Assigns an already-initialized local. No result. Lowering never
    /// produces this for a `const` binding.
    StoreLocal {
        /// The binding being assigned.
        local: LocalId,
        /// The value stored.
        value: ValueId,
    },
    /// Applies a unary operator with VM semantics. May run user code.
    Unary {
        /// The operator.
        op: UnaryOperator,
        /// The operand.
        operand: ValueId,
    },
    /// Applies a binary operator with VM semantics. May run user code.
    Binary {
        /// The operator.
        op: BinaryOperator,
        /// Left operand, evaluated first.
        lhs: ValueId,
        /// Right operand.
        rhs: ValueId,
    },
    /// Calls `callee` with `this` set to `undefined`, through the VM call
    /// boundary. May throw, run arbitrary code, and mutate shared state.
    Call {
        /// The function value being called.
        callee: ValueId,
        /// Arguments in source order.
        args: Vec<ValueId>,
    },
}

impl IrOp {
    /// Whether this operation defines a result value.
    pub fn has_result(&self) -> bool {
        !matches!(
            self,
            Self::DeclareLocal(_) | Self::InitLocal { .. } | Self::StoreLocal { .. }
        )
    }

    /// Calls `visit` for every value this operation reads, in order.
    pub fn for_each_operand(&self, mut visit: impl FnMut(ValueId)) {
        match self {
            Self::Constant(_) | Self::Argument(_) | Self::LoadLocal(_) | Self::DeclareLocal(_) => {}
            Self::InitLocal { value, .. } | Self::StoreLocal { value, .. } => visit(*value),
            Self::Unary { operand, .. } => visit(*operand),
            Self::Binary { lhs, rhs, .. } => {
                visit(*lhs);
                visit(*rhs);
            }
            Self::Call { callee, args } => {
                visit(*callee);
                args.iter().for_each(|arg| visit(*arg));
            }
        }
    }
}

/// One IR instruction.
#[derive(Debug, Clone, PartialEq)]
pub struct IrInst {
    /// The value this instruction defines, present exactly when
    /// [`IrOp::has_result`] is true.
    pub result: Option<ValueId>,
    /// What the instruction does.
    pub op: IrOp,
    /// Offset of the bytecode instruction this came from, for diagnostics
    /// and for the deoptimization records issue #493 will add.
    pub bytecode_offset: usize,
}

/// A control-flow edge: a target block plus the values bound to its
/// parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct Edge {
    /// The destination block.
    pub target: BlockId,
    /// One value per destination parameter, in order. These carry the
    /// bytecode operand stack across the edge.
    pub args: Vec<ValueId>,
}

/// How a block ends. Every block has exactly one terminator.
#[derive(Debug, Clone, PartialEq)]
pub enum Terminator {
    /// Continue unconditionally.
    Jump(Edge),
    /// Continue to `if_true` when `condition` is truthy (JavaScript
    /// `ToBoolean`), otherwise to `if_false`.
    Branch {
        /// The tested value.
        condition: ValueId,
        /// Taken when `condition` is truthy.
        if_true: Edge,
        /// Taken when `condition` is falsy.
        if_false: Edge,
    },
    /// Return a value to the caller.
    Return(ValueId),
}

impl Terminator {
    /// The outgoing edges, in a stable order (`if_true` before `if_false`).
    pub fn edges(&self) -> Vec<&Edge> {
        match self {
            Self::Jump(edge) => vec![edge],
            Self::Branch {
                if_true, if_false, ..
            } => vec![if_true, if_false],
            Self::Return(_) => Vec::new(),
        }
    }
}

/// A straight-line sequence of instructions ending in one terminator.
#[derive(Debug, Clone, PartialEq)]
pub struct IrBlock {
    /// Values defined on entry. They hold the bytecode operand stack, bottom
    /// first, so a predecessor edge must pass one argument per parameter.
    pub params: Vec<ValueId>,
    /// Instructions in program order.
    pub insts: Vec<IrInst>,
    /// How the block ends.
    pub terminator: Terminator,
    /// Offset of the first bytecode instruction in this block.
    pub start_offset: usize,
}

/// Metadata for a mutable lexical binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrLocal {
    /// The source name, for diagnostics.
    pub name: String,
    /// Declaration kind, which decides whether assignment is allowed.
    pub kind: VarKind,
    /// Offset of the declaring bytecode instruction.
    pub declared_at: usize,
}

/// A lowered function body: a control-flow graph of [`IrBlock`]s.
///
/// # Invariants
///
/// [`IrFunction::verify`] enforces these, and lowering only returns
/// functions that satisfy them:
///
/// 1. `entry` names an existing block with no parameters.
/// 2. Every [`ValueId`] below `value_count` is defined exactly once.
/// 3. Every use is dominated by its definition, and a definition in the same
///    block precedes its use.
/// 4. Every edge targets an existing block and passes exactly as many
///    arguments as the target has parameters.
/// 5. Every block is reachable from `entry`.
/// 6. Every [`LocalId`] names an entry of `locals`, and no `StoreLocal`
///    targets a `const` local.
/// 7. `IrInst::result` is present exactly when the operation defines one.
/// 8. `deopt_sites` is sorted by strictly increasing `bytecode_offset`, and
///    every site names only existing values and locals.
#[derive(Debug, Clone, PartialEq)]
pub struct IrFunction {
    /// Diagnostic name of the function, empty for a script.
    pub name: String,
    /// Declared parameter count of the bytecode function.
    pub param_count: u16,
    /// Blocks, indexed by [`BlockId`].
    pub blocks: Vec<IrBlock>,
    /// The first block executed.
    pub entry: BlockId,
    /// Bindings, indexed by [`LocalId`].
    pub locals: Vec<IrLocal>,
    /// Number of SSA values; ids run `0..value_count`.
    pub value_count: u32,
    /// A safe point for every reachable bytecode instruction, sorted by
    /// offset. See [`DeoptSite`].
    pub deopt_sites: Vec<DeoptSite>,
}

/// A violated [`IrFunction`] invariant, found by [`IrFunction::verify`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyError {
    /// The entry block is missing or has parameters.
    BadEntry,
    /// A value id is at or beyond `value_count`.
    ValueOutOfRange(ValueId),
    /// A value is defined more than once.
    DuplicateDefinition(ValueId),
    /// A value below `value_count` is never defined.
    UndefinedValue(ValueId),
    /// A value is used where its definition does not dominate the use.
    UseBeforeDefinition {
        /// Block containing the use.
        block: BlockId,
        /// The offending value.
        value: ValueId,
    },
    /// An edge names a block that does not exist, or a block was never
    /// terminated.
    UnknownBlock(BlockId),
    /// An edge passes the wrong number of arguments.
    EdgeArityMismatch {
        /// The destination block.
        target: BlockId,
        /// Parameters the destination declares.
        expected: usize,
        /// Arguments the edge passes.
        found: usize,
    },
    /// A block cannot be reached from the entry.
    UnreachableBlock(BlockId),
    /// An instruction names a local that does not exist.
    UnknownLocal(LocalId),
    /// A `StoreLocal` assigns a `const` local.
    StoreToConst(LocalId),
    /// A deoptimization site is out of order, duplicated, or names a value or
    /// local that does not exist.
    BadDeoptSite {
        /// The site's bytecode offset.
        offset: usize,
    },
    /// An instruction's `result` disagrees with its operation.
    ResultMismatch {
        /// Block containing the instruction.
        block: BlockId,
        /// Index of the instruction within the block.
        index: usize,
    },
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadEntry => write!(f, "entry block is missing or has parameters"),
            Self::ValueOutOfRange(v) => write!(f, "value v{} is out of range", v.0),
            Self::DuplicateDefinition(v) => write!(f, "value v{} is defined twice", v.0),
            Self::UndefinedValue(v) => write!(f, "value v{} is never defined", v.0),
            Self::UseBeforeDefinition { block, value } => {
                write!(f, "v{} used in b{} before it is defined", value.0, block.0)
            }
            Self::UnknownBlock(b) => write!(f, "block b{} does not exist or is open", b.0),
            Self::EdgeArityMismatch {
                target,
                expected,
                found,
            } => write!(
                f,
                "edge to b{} passes {found} arguments but the block takes {expected}",
                target.0
            ),
            Self::UnreachableBlock(b) => write!(f, "block b{} is unreachable", b.0),
            Self::UnknownLocal(l) => write!(f, "local l{} does not exist", l.0),
            Self::StoreToConst(l) => write!(f, "store to const local l{}", l.0),
            Self::BadDeoptSite { offset } => write!(f, "bad deoptimization site at {offset}"),
            Self::ResultMismatch { block, index } => write!(
                f,
                "instruction {index} of b{} has the wrong result slot",
                block.0
            ),
        }
    }
}

impl std::error::Error for VerifyError {}

impl IrFunction {
    /// Returns the block with this id, if it exists.
    pub fn block(&self, id: BlockId) -> Option<&IrBlock> {
        self.blocks.get(id.0 as usize)
    }

    /// Checks every invariant listed on [`IrFunction`].
    pub fn verify(&self) -> Result<(), VerifyError> {
        let block_count = self.blocks.len();
        match self.block(self.entry) {
            Some(entry) if entry.params.is_empty() => {}
            _ => return Err(VerifyError::BadEntry),
        }

        // Pass 1: structure, definitions (exactly once), edges, locals.
        let mut def_block: Vec<Option<usize>> = vec![None; self.value_count as usize];
        let mut define = |value: ValueId, block: usize| -> Result<(), VerifyError> {
            let slot = def_block
                .get_mut(value.0 as usize)
                .ok_or(VerifyError::ValueOutOfRange(value))?;
            if slot.is_some() {
                return Err(VerifyError::DuplicateDefinition(value));
            }
            *slot = Some(block);
            Ok(())
        };
        for (index, block) in self.blocks.iter().enumerate() {
            let id = BlockId(index as u32);
            for param in &block.params {
                define(*param, index)?;
            }
            for (position, inst) in block.insts.iter().enumerate() {
                if inst.result.is_some() != inst.op.has_result() {
                    return Err(VerifyError::ResultMismatch {
                        block: id,
                        index: position,
                    });
                }
                if let Some(result) = inst.result {
                    define(result, index)?;
                }
                match &inst.op {
                    IrOp::LoadLocal(local)
                    | IrOp::DeclareLocal(local)
                    | IrOp::InitLocal { local, .. } => {
                        self.check_local(*local)?;
                    }
                    IrOp::StoreLocal { local, .. } => {
                        let info = self.check_local(*local)?;
                        if info.kind == VarKind::Const {
                            return Err(VerifyError::StoreToConst(*local));
                        }
                    }
                    _ => {}
                }
            }
            for edge in block.terminator.edges() {
                let target = self
                    .block(edge.target)
                    .ok_or(VerifyError::UnknownBlock(edge.target))?;
                if target.params.len() != edge.args.len() {
                    return Err(VerifyError::EdgeArityMismatch {
                        target: edge.target,
                        expected: target.params.len(),
                        found: edge.args.len(),
                    });
                }
            }
        }
        if let Some(missing) = def_block.iter().position(Option::is_none) {
            return Err(VerifyError::UndefinedValue(ValueId(missing as u32)));
        }

        let mut previous_site: Option<usize> = None;
        for site in &self.deopt_sites {
            let ordered = previous_site.is_none_or(|previous| previous < site.bytecode_offset);
            let values_ok = site.stack.iter().all(|id| id.0 < self.value_count);
            let locals_ok = site
                .scopes
                .iter()
                .flatten()
                .flatten()
                .all(|local| (local.0 as usize) < self.locals.len());
            if !(ordered && values_ok && locals_ok) {
                return Err(VerifyError::BadDeoptSite {
                    offset: site.bytecode_offset,
                });
            }
            previous_site = Some(site.bytecode_offset);
        }

        // Pass 2: reachability and dominators (iterative set intersection;
        // functions are small and blocks are few).
        let mut reachable = vec![false; block_count];
        let mut stack = vec![self.entry.0 as usize];
        while let Some(index) = stack.pop() {
            if std::mem::replace(&mut reachable[index], true) {
                continue;
            }
            for edge in self.blocks[index].terminator.edges() {
                stack.push(edge.target.0 as usize);
            }
        }
        if let Some(index) = reachable.iter().position(|seen| !seen) {
            return Err(VerifyError::UnreachableBlock(BlockId(index as u32)));
        }
        let mut preds: Vec<Vec<usize>> = vec![Vec::new(); block_count];
        for (index, block) in self.blocks.iter().enumerate() {
            for edge in block.terminator.edges() {
                preds[edge.target.0 as usize].push(index);
            }
        }
        let entry = self.entry.0 as usize;
        let mut dom: Vec<Vec<bool>> = (0..block_count)
            .map(|index| {
                if index == entry {
                    (0..block_count).map(|other| other == entry).collect()
                } else {
                    vec![true; block_count]
                }
            })
            .collect();
        let mut changed = true;
        while changed {
            changed = false;
            for index in (0..block_count).filter(|index| *index != entry) {
                let mut next = vec![true; block_count];
                for pred in &preds[index] {
                    for (slot, inherited) in next.iter_mut().zip(&dom[*pred]) {
                        *slot &= *inherited;
                    }
                }
                next[index] = true;
                if next != dom[index] {
                    dom[index] = next;
                    changed = true;
                }
            }
        }

        // Pass 3: every use is dominated by its definition.
        for (index, block) in self.blocks.iter().enumerate() {
            let id = BlockId(index as u32);
            let mut seen_here: Vec<ValueId> = block.params.clone();
            let check = |value: ValueId, seen_here: &[ValueId]| -> Result<(), VerifyError> {
                let defined_in = def_block
                    .get(value.0 as usize)
                    .copied()
                    .flatten()
                    .ok_or(VerifyError::ValueOutOfRange(value))?;
                let ok = if defined_in == index {
                    seen_here.contains(&value)
                } else {
                    dom[index][defined_in]
                };
                ok.then_some(())
                    .ok_or(VerifyError::UseBeforeDefinition { block: id, value })
            };
            for inst in &block.insts {
                let mut failure = Ok(());
                inst.op.for_each_operand(|value| {
                    if failure.is_ok() {
                        failure = check(value, &seen_here);
                    }
                });
                failure?;
                seen_here.extend(inst.result);
            }
            match &block.terminator {
                Terminator::Return(value) => check(*value, &seen_here)?,
                Terminator::Branch { condition, .. } => check(*condition, &seen_here)?,
                Terminator::Jump(_) => {}
            }
            for edge in block.terminator.edges() {
                for arg in &edge.args {
                    check(*arg, &seen_here)?;
                }
            }
        }
        Ok(())
    }

    fn check_local(&self, local: LocalId) -> Result<&IrLocal, VerifyError> {
        self.locals
            .get(local.0 as usize)
            .ok_or(VerifyError::UnknownLocal(local))
    }
}

impl fmt::Display for IrFunction {
    /// Renders a deterministic listing, one block per paragraph.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "fn {:?} (params {})", self.name, self.param_count)?;
        for (index, block) in self.blocks.iter().enumerate() {
            let params: Vec<String> = block.params.iter().map(|v| format!("v{}", v.0)).collect();
            writeln!(
                f,
                "b{index}({}):  ; bytecode {}",
                params.join(", "),
                block.start_offset
            )?;
            for inst in &block.insts {
                let lhs = inst
                    .result
                    .map(|v| format!("v{} = ", v.0))
                    .unwrap_or_default();
                writeln!(f, "  {lhs}{}", format_op(&inst.op))?;
            }
            writeln!(f, "  {}", format_terminator(&block.terminator))?;
        }
        Ok(())
    }
}

fn format_op(op: &IrOp) -> String {
    match op {
        IrOp::Constant(c) => format!("const {c:?}"),
        IrOp::Argument(i) => format!("arg {i}"),
        IrOp::LoadLocal(l) => format!("load l{}", l.0),
        IrOp::DeclareLocal(l) => format!("declare l{}", l.0),
        IrOp::InitLocal { local, value } => format!("init l{} <- v{}", local.0, value.0),
        IrOp::StoreLocal { local, value } => format!("store l{} <- v{}", local.0, value.0),
        IrOp::Unary { op, operand } => format!("{op:?} v{}", operand.0),
        IrOp::Binary { op, lhs, rhs } => format!("{op:?} v{}, v{}", lhs.0, rhs.0),
        IrOp::Call { callee, args } => {
            let args: Vec<String> = args.iter().map(|v| format!("v{}", v.0)).collect();
            format!("call v{}({})", callee.0, args.join(", "))
        }
    }
}

fn format_edge(edge: &Edge) -> String {
    let args: Vec<String> = edge.args.iter().map(|v| format!("v{}", v.0)).collect();
    format!("b{}({})", edge.target.0, args.join(", "))
}

fn format_terminator(terminator: &Terminator) -> String {
    match terminator {
        Terminator::Jump(edge) => format!("jump {}", format_edge(edge)),
        Terminator::Branch {
            condition,
            if_true,
            if_false,
        } => format!(
            "branch v{} ? {} : {}",
            condition.0,
            format_edge(if_true),
            format_edge(if_false)
        ),
        Terminator::Return(value) => format!("return v{}", value.0),
    }
}

/// Incrementally builds a verified [`IrFunction`].
///
/// Blocks are created first (so branches can name forward targets), filled
/// with instructions, and then given a terminator. [`IrBuilder::finish`]
/// refuses to produce a function that violates an [`IrFunction`] invariant.
#[derive(Debug)]
pub struct IrBuilder {
    name: String,
    param_count: u16,
    blocks: Vec<IrBlock>,
    terminated: Vec<bool>,
    locals: Vec<IrLocal>,
    deopt_sites: Vec<DeoptSite>,
    next_value: u32,
}

impl IrBuilder {
    /// Starts a function. The first block created becomes the entry.
    pub fn new(name: impl Into<String>, param_count: u16) -> Self {
        Self {
            name: name.into(),
            param_count,
            blocks: Vec::new(),
            terminated: Vec::new(),
            locals: Vec::new(),
            deopt_sites: Vec::new(),
            next_value: 0,
        }
    }

    /// Allocates a fresh value id.
    pub fn new_value(&mut self) -> ValueId {
        let id = ValueId(self.next_value);
        self.next_value += 1;
        id
    }

    /// Creates a block with `param_count` fresh parameters and returns its
    /// id. The block is unterminated until [`Self::terminate`] is called.
    pub fn new_block(&mut self, param_count: usize, start_offset: usize) -> BlockId {
        let params = (0..param_count).map(|_| self.new_value()).collect();
        self.blocks.push(IrBlock {
            params,
            insts: Vec::new(),
            // Placeholder replaced by `terminate`; `finish` rejects blocks
            // that never got one.
            terminator: Terminator::Return(ValueId(u32::MAX)),
            start_offset,
        });
        self.terminated.push(false);
        BlockId((self.blocks.len() - 1) as u32)
    }

    /// Returns a block's parameter values.
    pub fn params(&self, block: BlockId) -> &[ValueId] {
        &self.blocks[block.0 as usize].params
    }

    /// Declares a mutable binding.
    pub fn new_local(&mut self, local: IrLocal) -> LocalId {
        self.locals.push(local);
        LocalId((self.locals.len() - 1) as u32)
    }

    /// Records a safe point. Sites may be added in any order;
    /// [`Self::finish`] sorts them by offset.
    pub fn add_deopt_site(&mut self, site: DeoptSite) {
        self.deopt_sites.push(site);
    }

    /// Returns a declared binding's metadata.
    ///
    /// # Panics
    ///
    /// Panics if `local` was not returned by [`Self::new_local`].
    pub fn local(&self, local: LocalId) -> &IrLocal {
        &self.locals[local.0 as usize]
    }

    /// Appends an instruction, allocating its result value when the
    /// operation defines one.
    pub fn push(&mut self, block: BlockId, op: IrOp, bytecode_offset: usize) -> Option<ValueId> {
        let result = op.has_result().then(|| self.new_value());
        self.blocks[block.0 as usize].insts.push(IrInst {
            result,
            op,
            bytecode_offset,
        });
        result
    }

    /// Sets a block's terminator.
    pub fn terminate(&mut self, block: BlockId, terminator: Terminator) {
        self.blocks[block.0 as usize].terminator = terminator;
        self.terminated[block.0 as usize] = true;
    }

    /// Finishes the function, or reports the first violated invariant.
    ///
    /// A block that was never terminated is reported as
    /// [`VerifyError::UnknownBlock`] for that block.
    pub fn finish(self) -> Result<IrFunction, VerifyError> {
        if let Some(open) = self.terminated.iter().position(|done| !done) {
            return Err(VerifyError::UnknownBlock(BlockId(open as u32)));
        }
        let mut deopt_sites = self.deopt_sites;
        deopt_sites.sort_by_key(|site| site.bytecode_offset);
        let function = IrFunction {
            name: self.name,
            param_count: self.param_count,
            blocks: self.blocks,
            entry: BlockId(0),
            locals: self.locals,
            value_count: self.next_value,
            deopt_sites,
        };
        function.verify()?;
        Ok(function)
    }
}
