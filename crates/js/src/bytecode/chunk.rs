//! Storage for bytecode instructions and their constants.

use super::Instruction;
use crate::Value;
use std::sync::Arc;

/// A source position associated with a bytecode instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceLocation {
    /// Zero-based UTF-8 byte offset in the source text.
    pub offset: u32,
    /// One-based source line.
    pub line: u32,
    /// One-based character column.
    pub column: u32,
}

/// The text and name of the script a chunk was compiled from, shared by
/// every chunk of that script so runtime errors can report positions.
#[derive(Debug, PartialEq)]
pub struct ScriptSource {
    /// The script's URL or another host-chosen name, if any.
    pub name: Option<Arc<str>>,
    /// The complete source text.
    pub text: Arc<str>,
}

impl ScriptSource {
    /// Creates the source record for `text` named `name`.
    pub fn new(name: Option<String>, text: &str) -> Self {
        Self {
            name: name.map(Arc::from),
            text: Arc::from(text),
        }
    }

    /// The one-based line and character column of byte `offset`.
    ///
    /// This scans the text up to `offset`, so it is meant for the rare error
    /// path rather than per-instruction use.
    pub fn location(&self, offset: usize) -> SourceLocation {
        let mut end = offset.min(self.text.len());
        while !self.text.is_char_boundary(end) {
            end -= 1;
        }
        let prefix = &self.text[..end];
        let line_start = prefix.rfind('\n').map_or(0, |index| index + 1);
        let saturate = |value: usize| u32::try_from(value).unwrap_or(u32::MAX);
        SourceLocation {
            offset: saturate(offset),
            line: saturate(prefix.bytes().filter(|byte| *byte == b'\n').count() + 1),
            column: saturate(prefix[line_start..].chars().count() + 1),
        }
    }
}

/// An owned sequence of instructions and the values referenced by them.
#[derive(Debug, Clone, PartialEq)]
pub struct Chunk {
    /// Instructions in execution order.
    pub code: Vec<Instruction>,
    /// Constants addressed by [`Instruction::Constant`] operands.
    pub constants: Vec<Value>,
    /// Binding names used to produce useful VM errors.
    pub names: Vec<String>,
    /// Compiled functions addressed by [`Instruction::MakeFunction`],
    /// [`Instruction::DefineClass`], and [`Instruction::DefineMethod`].
    pub functions: Vec<Arc<FunctionTemplate>>,
    /// Sparse source locations: `(instruction offset, location)` pairs in
    /// increasing instruction order, recorded only for instructions that
    /// commonly fail (calls, `new`, and property reads). A location whose
    /// `line` is 0 has only its byte `offset` and is resolved against
    /// [`Self::source`] when an error needs it.
    pub locations: Vec<(usize, SourceLocation)>,
    /// The script this chunk was compiled from, when the compiler had it.
    pub source: Option<Arc<ScriptSource>>,
}

/// How a compiled function behaves when called or constructed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallableKind {
    /// A `function` declaration or expression: callable and constructible with `new`.
    Function,
    /// An arrow function: callable but not constructible with `new`.
    Arrow,
    /// A class method: callable with a receiver, never constructible.
    Method,
    /// A class constructor with no superclass. It must be run with `new`.
    BaseConstructor,
    /// A constructor of a class with a superclass. It must be run with
    /// `new`, and `this` exists only after `super(...)` returns.
    DerivedConstructor,
    /// The implicit constructor of a derived class without its own
    /// `constructor`: it forwards every argument to the parent constructor.
    DefaultDerivedConstructor,
}

impl CallableKind {
    /// Whether `new` may run a function of this kind.
    pub fn is_constructor(self) -> bool {
        !matches!(self, Self::Method | Self::Arrow)
    }

    /// Whether this kind is a class constructor.
    pub fn is_class(self) -> bool {
        matches!(
            self,
            Self::BaseConstructor | Self::DerivedConstructor | Self::DefaultDerivedConstructor
        )
    }
}

/// The compiled, shareable form of one function or method body.
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionTemplate {
    /// The name shown in diagnostics; a class constructor uses the class name.
    pub name: String,
    /// How the function is called and constructed.
    pub kind: CallableKind,
    /// Number of declared parameters. Extra arguments are ignored and
    /// missing ones are `undefined`.
    pub param_count: u16,
    /// Captured environments required by this function, in creation order.
    pub captures: Vec<CaptureSource>,
    /// Whether the body is strict-mode code: it or an enclosing function or
    /// script begins with a `"use strict"` directive. A strict ordinary
    /// function called without a receiver sees `this` as `undefined`; a
    /// sloppy one sees the global object. Other strict-mode restrictions are
    /// not enforced.
    pub strict: bool,
    /// Whether calls run the body as an async function, returning a promise.
    pub is_async: bool,
    /// Whether calls return a generator object that runs the body lazily.
    pub is_generator: bool,
    /// The function body, shared by every function value made from this
    /// template. Its [`Chunk::functions`] hold nested templates.
    pub chunk: Arc<Chunk>,
}

/// Describes where a closure obtains one of its captured bindings when it is
/// created.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureSource {
    /// A binding in the currently running function's lexical scope chain.
    Local {
        /// Scope depth in the current frame.
        depth: u16,
        /// Slot within that scope.
        slot: u16,
    },
    /// A binding already captured by the currently running function.
    Capture {
        /// Index of the binding in the current function's captures.
        index: u16,
    },
}

impl Chunk {
    /// Creates an empty chunk.
    pub fn new() -> Self {
        Self {
            code: Vec::new(),
            constants: Vec::new(),
            names: Vec::new(),
            functions: Vec::new(),
            locations: Vec::new(),
            source: None,
        }
    }

    /// Adds a compiled function and returns its pool index.
    pub fn add_function(&mut self, template: FunctionTemplate) -> Result<u16, &'static str> {
        let index = u16::try_from(self.functions.len()).map_err(|_| "function pool is full")?;
        self.functions.push(Arc::new(template));
        Ok(index)
    }

    /// Appends an instruction and returns its instruction offset.
    pub fn emit(&mut self, instruction: Instruction) -> usize {
        self.emit_at(instruction, None)
    }

    /// Appends an instruction with an optional source location.
    pub fn emit_at(&mut self, instruction: Instruction, location: Option<SourceLocation>) -> usize {
        let offset = self.code.len();
        self.code.push(instruction);
        if let Some(location) = location {
            self.locations.push((offset, location));
        }
        offset
    }

    /// Records that the most recently emitted instruction comes from source
    /// byte `offset`. Consecutive instructions from one offset share an
    /// entry, so the table stays sparse.
    pub fn mark_last_instruction(&mut self, offset: usize) {
        let Some(instruction) = self.code.len().checked_sub(1) else {
            return;
        };
        let Ok(offset) = u32::try_from(offset) else {
            return;
        };
        if self
            .locations
            .last()
            .is_some_and(|(at, location)| *at >= instruction || location.offset == offset)
        {
            return;
        }
        self.locations.push((
            instruction,
            SourceLocation {
                offset,
                line: 0,
                column: 0,
            },
        ));
    }

    /// Returns the source location recorded for exactly this instruction.
    pub fn location(&self, offset: usize) -> Option<SourceLocation> {
        let index = self
            .locations
            .binary_search_by_key(&offset, |(at, _)| *at)
            .ok()?;
        Some(self.resolve(self.locations[index].1))
    }

    /// The source location to report for an error raised by the
    /// instruction at `offset`: the nearest recorded location at or before
    /// it, or else the first one after it (for example the call whose
    /// callee name failed to resolve), with its line and column resolved.
    pub fn error_location(&self, offset: usize) -> Option<SourceLocation> {
        let index = match self.locations.binary_search_by_key(&offset, |(at, _)| *at) {
            Ok(index) => index,
            Err(0) if self.locations.is_empty() => return None,
            Err(0) => 0,
            Err(index) => index - 1,
        };
        Some(self.resolve(self.locations[index].1))
    }

    /// Fills in the line and column of an offset-only location.
    fn resolve(&self, location: SourceLocation) -> SourceLocation {
        match &self.source {
            Some(source) if location.line == 0 => source.location(location.offset as usize),
            _ => location,
        }
    }

    /// Removes the location entries of instructions `at..at + count` and
    /// shifts later entries back, after those instructions were deleted.
    pub(crate) fn remove_locations(&mut self, at: usize, count: usize) {
        self.locations
            .retain(|(offset, _)| *offset < at || *offset >= at + count);
        for (offset, _) in &mut self.locations {
            if *offset >= at + count {
                *offset -= count;
            }
        }
    }

    /// Renders this chunk in a deterministic, human-readable format.
    pub fn disassemble(&self) -> String {
        self.disassemble_named("script")
    }

    /// Renders this chunk with a caller-provided function/chunk name.
    pub fn disassemble_named(&self, name: &str) -> String {
        use std::fmt::Write;
        let mut output = format!("== {name} ==\n");
        for (offset, instruction) in self.code.iter().enumerate() {
            let location = self
                .location(offset)
                .filter(|position| position.line > 0)
                .map(|position| format!("{}:{} ", position.line, position.column))
                .unwrap_or_default();
            let _ = writeln!(
                output,
                "{offset:04} {location}{}",
                self.format_instruction(instruction)
            );
        }
        output
    }

    fn format_instruction(&self, instruction: &Instruction) -> String {
        match instruction {
            Instruction::Constant(index) => match self.constants.get(usize::from(*index)) {
                Some(value) => format!("CONSTANT {index} ({value:?})"),
                None => format!("CONSTANT {index} (<invalid>)"),
            },
            Instruction::Jump(target) => format!("JUMP -> {target:04}"),
            Instruction::JumpIfFalse(target) => format!("JUMP_IF_FALSE -> {target:04}"),
            Instruction::JumpIfTrue(target) => format!("JUMP_IF_TRUE -> {target:04}"),
            Instruction::JumpIfNullish(target) => format!("JUMP_IF_NULLISH -> {target:04}"),
            Instruction::EnterTry(target) => format!("ENTER_TRY -> {target:04}"),
            Instruction::DeclareGlobal { slot, name, .. }
            | Instruction::DeclareLocal { slot, name, .. }
            | Instruction::InitializeGlobal { slot, name }
            | Instruction::InitializeLocal { slot, name, .. }
            | Instruction::StoreGlobal { slot, name }
            | Instruction::StoreLocal { slot, name, .. }
            | Instruction::LoadGlobal { slot, name }
            | Instruction::LoadLocal { slot, name, .. } => {
                let binding = self
                    .names
                    .get(usize::from(*name))
                    .map(String::as_str)
                    .unwrap_or("<invalid>");
                format!("{instruction:?} ({binding:?}, slot {slot})")
            }
            Instruction::LoadUnresolved { name }
            | Instruction::StoreUnresolved { name }
            | Instruction::TypeofUnresolved { name } => {
                let binding = self
                    .names
                    .get(usize::from(*name))
                    .map(String::as_str)
                    .unwrap_or("<invalid>");
                format!("{instruction:?} ({binding:?})")
            }
            other => format!("{other:?}"),
        }
    }

    /// Returns the offset where the next instruction will be emitted.
    pub fn current_offset(&self) -> usize {
        self.code.len()
    }

    /// Emits a jump with a placeholder target and returns its offset.
    pub fn emit_jump(&mut self, instruction: Instruction) -> Result<usize, &'static str> {
        if !matches!(
            instruction,
            Instruction::Jump(_)
                | Instruction::JumpIfFalse(_)
                | Instruction::JumpIfTrue(_)
                | Instruction::JumpIfNullish(_)
                | Instruction::IteratorNext(_)
                | Instruction::DelegateNext(_)
                | Instruction::EnterTry(_)
        ) {
            return Err("instruction is not patchable");
        }
        Ok(self.emit(instruction))
    }

    /// Replaces a placeholder jump target with a valid instruction offset.
    pub fn patch_jump(&mut self, offset: usize, target: usize) -> Result<(), &'static str> {
        if target > self.code.len() {
            return Err("jump target is outside the chunk");
        }
        let instruction = self.code.get_mut(offset).ok_or("jump offset is invalid")?;
        match instruction {
            Instruction::Jump(target_slot)
            | Instruction::JumpIfFalse(target_slot)
            | Instruction::JumpIfTrue(target_slot)
            | Instruction::JumpIfNullish(target_slot)
            | Instruction::IteratorNext(target_slot)
            | Instruction::DelegateNext(target_slot)
            | Instruction::EnterTry(target_slot) => *target_slot = target,
            _ => return Err("instruction is not patchable"),
        }
        Ok(())
    }

    /// Adds an owned constant and returns its pool index.
    pub fn add_constant(&mut self, value: Value) -> Result<u16, &'static str> {
        let index = u16::try_from(self.constants.len()).map_err(|_| "constant pool is full")?;
        self.constants.push(value);
        Ok(index)
    }

    /// Adds a binding name and returns its pool index.
    pub fn add_name(&mut self, name: &str) -> Result<u16, &'static str> {
        if let Some(index) = self.names.iter().position(|entry| entry == name) {
            return u16::try_from(index).map_err(|_| "binding name pool is full");
        }
        let index = u16::try_from(self.names.len()).map_err(|_| "binding name pool is full")?;
        self.names.push(name.to_owned());
        Ok(index)
    }
}

impl Default for Chunk {
    fn default() -> Self {
        Self::new()
    }
}
