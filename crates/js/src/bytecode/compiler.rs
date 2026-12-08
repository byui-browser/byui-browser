//! AST-to-bytecode compiler.

use super::{CallableKind, CaptureSource, Chunk, FunctionTemplate, Instruction};
use crate::Value;
use crate::ast::{
    ArrowBody, Expr, FieldDefinition, FunctionFlags, MemberProperty, ObjectPropertyKind, Program,
    PropertyKey, Statement, VarKind,
};
use crate::stack::StackGuard;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::rc::Rc;
use std::sync::Arc;

#[path = "classes.rs"]
mod classes;
#[path = "control_flow.rs"]
mod control_flow;
#[path = "expressions.rs"]
mod expressions;
#[path = "patterns.rs"]
mod patterns;

/// A source construct that the initial bytecode compiler cannot lower yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompileError {
    /// Human-readable description of the unsupported construct.
    pub message: String,
    /// Whether the compiler rejected syntax it does not support yet.
    pub unsupported: bool,
    /// Source location of the unsupported construct, when the compiler has one.
    pub location: Option<super::SourceLocation>,
}

impl CompileError {
    fn unsupported(construct: &str) -> Self {
        log::warn!("bytecode compiler does not support {construct}");
        Self {
            message: format!("bytecode compiler does not support {construct} yet"),
            unsupported: true,
            location: None,
        }
    }

    /// Compilation stopped because the native stack budget was exhausted.
    fn stack_overflow() -> Self {
        log::warn!("bytecode compiler exhausted the native stack budget");
        Self {
            message: "Maximum call stack size exceeded".into(),
            unsupported: false,
            location: None,
        }
    }

    /// A compilation failure that is not about unsupported syntax.
    fn invalid(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            unsupported: false,
            location: None,
        }
    }

    /// Returns whether compilation rejected syntax that has not been lowered.
    pub fn is_unsupported(&self) -> bool {
        self.unsupported
    }

    /// Returns whether compilation stopped on a native stack limit.
    pub fn is_limit(&self) -> bool {
        !self.unsupported && self.message == "Maximum call stack size exceeded"
    }

    /// Attaches a source location to this compilation failure.
    pub fn with_location(mut self, location: super::SourceLocation) -> Self {
        self.location = Some(location);
        self
    }
}

impl fmt::Display for CompileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)?;
        if let Some(location) = self.location {
            write!(
                formatter,
                " at line {}, column {}",
                location.line, location.column
            )?;
        }
        Ok(())
    }
}

impl std::error::Error for CompileError {}

/// Compiles supported expressions and variable bindings into a fresh [`Chunk`].
///
/// A compiler for a nested function borrows the compiler of the code around
/// it, so names the function does not declare resolve outward on demand:
/// only bindings a closure actually uses are captured, and capturing costs
/// nothing for bindings it never names.
pub struct Compiler<'p> {
    chunk: Chunk,
    scopes: Vec<Scope>,
    /// `None` for the top-level program, otherwise the kind of function being
    /// compiled. Scope 0 is the global scope only when this is `None`.
    function: Option<CallableKind>,
    /// Whether the function being compiled is async or a generator.
    flags: FunctionFlags,
    /// The compiler of the enclosing code, for nested functions.
    parent: Option<&'p mut dyn Enclosing>,
    /// Captured bindings available to this function.
    captures: HashMap<String, Binding>,
    /// Runtime sources for this function's captured bindings.
    capture_sources: Vec<CaptureSource>,
    /// Number of statement-level values on the operand stack: completion
    /// values waiting in enclosing sequences and loops. `break`, `continue`,
    /// and `return` use it to discard exactly the values they leave behind.
    live: usize,
    /// Enclosing loops and exception handlers of the code being compiled,
    /// outermost first.
    control: Vec<Control>,
    /// For each optional chain being compiled, the `?.` jumps waiting for the
    /// chain's end, each with the number of extra values it must discard.
    optional_exits: Vec<Vec<(usize, usize)>>,
    /// Native stack budget shared by this compiler and any nested function
    /// compilers it creates, so deep trees fail as a limit error.
    stack: StackGuard,
    /// Lazily-created implicit `arguments` binding for ordinary functions.
    implicit_arguments: Option<Binding>,
    /// Function declarations already created when their scope was entered.
    /// Their statements compile to nothing where they appear. Keyed by
    /// address because the AST outlives compilation.
    hoisted: HashSet<*const Statement>,
    /// Whether the code being compiled is strict-mode code.
    strict: bool,
    /// Pool indices of binding names, so lookups stay constant-time.
    name_indices: HashMap<String, u16>,
    /// Pool indices of string constants, shared by every use of a string.
    string_constants: HashMap<String, u16>,
    /// Pool indices of number constants, keyed by their bit pattern.
    number_constants: HashMap<u64, u16>,
    /// Pool index of the `undefined` constant, once added.
    undefined_constant: Option<u16>,
    /// Number of closures created by the code compiled so far, used to skip
    /// per-iteration scope copies in loops that create none.
    closures: usize,
    /// Instance fields a derived constructor initializes after `super(...)`.
    field_initializers: Option<Rc<[FieldDefinition]>>,
}

impl fmt::Debug for Compiler<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Compiler")
            .field("function", &self.function)
            .field("scopes", &self.scopes.len())
            .finish_non_exhaustive()
    }
}

/// Name resolution offered by an enclosing compiler to a nested function.
trait Enclosing {
    /// Resolves `name` as seen from a function being compiled at the current
    /// position, capturing it into this compiler first when it comes from
    /// further out.
    fn lookup_for_child(&mut self, name: &str) -> Result<Option<Outer>, CompileError>;
}

/// Where an enclosing compiler found a name.
#[derive(Debug, Clone, Copy)]
enum Outer {
    /// A top-level binding, addressed by name at runtime.
    Global(Binding),
    /// A binding the nested function captures from `source` when created.
    Captured {
        /// Where the closure finds the binding when it is created.
        source: CaptureSource,
        /// Declaration kind, for constant checks.
        kind: VarKind,
    },
}

/// A construct that an abrupt exit may have to leave.
#[derive(Debug, Clone)]
enum Control {
    /// A `while` loop.
    Loop {
        /// Optional label targeting this loop.
        label: Option<String>,
        /// Value of `Compiler::live` inside the loop body.
        live: usize,
        /// Number of compile-time scopes outside the loop body.
        scopes: usize,
        /// Scope depth retained by `continue` for a lexical `for` loop.
        continue_scopes: usize,
        /// Jump target for `continue`; `usize::MAX` means the update target
        /// is not known yet and jumps are kept in `continues`.
        continue_target: usize,
        /// `break` jumps, patched to the loop exit.
        breaks: Vec<usize>,
        /// `continue` jumps waiting for the update target.
        continues: Vec<usize>,
        /// Whether this loop owns an active iterator state.
        iterator: bool,
    },
    /// A switch or labeled non-loop statement that can receive `break`.
    Breakable {
        /// Optional label.
        label: Option<String>,
        /// Statement completion stack depth.
        live: usize,
        /// Scope depth to restore.
        scopes: usize,
        /// Break jumps. `break` leaves the latest value produced inside the
        /// statement, or the statement's pending completion, as its result.
        breaks: Vec<usize>,
    },
    /// An active runtime exception handler.
    Handler {
        /// Value of `Compiler::live` where the handler was entered.
        live: usize,
        /// Number of compile-time scopes where the handler was entered.
        scopes: usize,
        /// The `finally` block that runs when this handler's region is left.
        finally: Option<Rc<[Statement]>>,
    },
}

#[derive(Debug)]
struct Scope {
    bindings: HashMap<String, Binding>,
    slots: u16,
}

#[derive(Debug, Clone, Copy)]
struct Binding {
    scope: usize,
    slot: u16,
    kind: VarKind,
    global: bool,
    capture: Option<u16>,
}

impl Compiler<'static> {
    /// Creates a compiler with an empty constant pool and instruction stream.
    pub fn new() -> Self {
        Self::with_parent(
            None,
            None,
            FunctionFlags::default(),
            StackGuard::new(),
            false,
        )
    }
}

impl<'p> Compiler<'p> {
    fn with_parent(
        parent: Option<&'p mut dyn Enclosing>,
        function: Option<CallableKind>,
        flags: FunctionFlags,
        stack: StackGuard,
        strict: bool,
    ) -> Self {
        Self {
            chunk: Chunk::new(),
            scopes: vec![Scope {
                bindings: HashMap::new(),
                slots: 0,
            }],
            function,
            flags,
            parent,
            captures: HashMap::new(),
            capture_sources: Vec::new(),
            live: 0,
            control: Vec::new(),
            optional_exits: Vec::new(),
            stack,
            implicit_arguments: None,
            hoisted: HashSet::new(),
            strict,
            name_indices: HashMap::new(),
            string_constants: HashMap::new(),
            number_constants: HashMap::new(),
            undefined_constant: None,
            closures: 0,
            field_initializers: None,
        }
    }

    /// Fails when recursive lowering has used up the engine stack budget.
    fn check_stack(&self) -> Result<(), CompileError> {
        if self.stack.exhausted() {
            Err(CompileError::stack_overflow())
        } else {
            Ok(())
        }
    }

    /// Creates the compiler for a function body nested in this compiler's
    /// code. Its free names resolve through this compiler.
    fn child(&mut self, kind: CallableKind, flags: FunctionFlags) -> Compiler<'_> {
        let stack = self.stack;
        let strict = self.strict;
        let source = self.chunk.source.clone();
        let mut child = Compiler::with_parent(Some(self), Some(kind), flags, stack, strict);
        child.chunk.source = source;
        child
    }

    /// Records the source text this compiler's program was parsed from, so
    /// the compiled chunks carry a position table for runtime errors.
    pub fn with_source(mut self, source: Arc<super::ScriptSource>) -> Self {
        self.chunk.source = Some(source);
        self
    }

    /// Records `position` for the instruction just emitted.
    fn mark(&mut self, position: crate::ast::Position) {
        if self.chunk.source.is_some()
            && let Some(offset) = position.offset()
        {
            self.chunk.mark_last_instruction(offset);
        }
    }

    /// Whether `scope` is the program's global scope.
    fn is_global_scope(&self, scope: usize) -> bool {
        scope == 0 && self.function.is_none()
    }

    /// Compiles one function or method body into a template.
    fn compile_function(
        &mut self,
        name: &str,
        kind: CallableKind,
        flags: FunctionFlags,
        params: &[String],
        body: &[Statement],
    ) -> Result<FunctionTemplate, CompileError> {
        self.compile_function_with_fields(name, kind, flags, params, body, None)
    }

    /// Compiles a function body, with the instance fields a class
    /// constructor initializes.
    fn compile_function_with_fields(
        &mut self,
        name: &str,
        kind: CallableKind,
        flags: FunctionFlags,
        params: &[String],
        body: &[Statement],
        fields: Option<Rc<[FieldDefinition]>>,
    ) -> Result<FunctionTemplate, CompileError> {
        if flags.is_async && flags.is_generator {
            return Err(CompileError::unsupported("async generator functions"));
        }
        let param_count = u16::try_from(params.len())
            .map_err(|_| CompileError::invalid("function has too many parameters"))?;
        log::trace!("compiling function `{name}` ({} params)", params.len());
        self.closures += 1;
        let mut compiler = self.child(kind, flags);
        compiler.strict |= has_use_strict(body);
        for param in params {
            compiler.add_binding(0, param, VarKind::Var)?;
        }
        compiler.collect_block_bindings(0, body)?;
        for statement in body {
            compiler.collect_vars(statement)?;
        }
        let enter = compiler.chunk.emit(Instruction::EnterScope(0));
        compiler.emit_scope_declarations(0)?;
        for (position, param) in params.iter().enumerate() {
            let argument = u16::try_from(position)
                .map_err(|_| CompileError::invalid("function has too many parameters"))?;
            compiler.chunk.emit(Instruction::LoadArgument(argument));
            compiler.emit_initialize(param)?;
        }
        // Declarations replace a parameter of the same name, as in JavaScript.
        compiler.hoist_functions(body)?;
        // Room for initializing `arguments`, which is only known to be needed
        // once the body (and every closure inside it) has been compiled.
        // Until then the two slots are a jump over themselves.
        let arguments_slot = compiler.chunk.current_offset();
        compiler.chunk.emit(Instruction::Jump(arguments_slot + 2));
        compiler.chunk.emit(Instruction::Jump(arguments_slot + 2));
        match &fields {
            Some(fields) if kind == CallableKind::DerivedConstructor => {
                compiler.field_initializers = Some(Rc::clone(fields));
            }
            Some(fields) => compiler.emit_field_initializers(fields)?,
            None => {}
        }
        compiler.compile_sequence(body, false)?;
        compiler.chunk.code[enter] = Instruction::EnterScope(compiler.scopes[0].slots);
        compiler.constant(Value::Undefined)?;
        compiler.chunk.emit(Instruction::Return);
        if let Some(binding) = compiler.implicit_arguments {
            let name = compiler.name("arguments")?;
            compiler.chunk.code[arguments_slot] = Instruction::LoadArguments;
            compiler.chunk.code[arguments_slot + 1] = Instruction::InitializeLocal {
                depth: 0,
                slot: binding.slot,
                name,
            };
        } else {
            remove_instructions(&mut compiler.chunk, arguments_slot, 2);
        }
        Ok(FunctionTemplate {
            name: name.to_owned(),
            kind,
            param_count,
            captures: compiler.capture_sources,
            strict: compiler.strict,
            is_async: flags.is_async,
            is_generator: flags.is_generator,
            chunk: Arc::new(compiler.chunk),
        })
    }

    /// Compiles an expression-bodied arrow, whose final expression is its return value.
    fn compile_arrow_expression(
        &mut self,
        params: &[String],
        expression: &Expr,
        flags: FunctionFlags,
    ) -> Result<FunctionTemplate, CompileError> {
        let param_count = u16::try_from(params.len())
            .map_err(|_| CompileError::invalid("function has too many parameters"))?;
        self.closures += 1;
        let mut compiler = self.child(CallableKind::Arrow, flags);
        for param in params {
            compiler.add_binding(0, param, VarKind::Var)?;
        }
        let enter = compiler.chunk.emit(Instruction::EnterScope(0));
        for (position, param) in params.iter().enumerate() {
            let argument = u16::try_from(position)
                .map_err(|_| CompileError::invalid("function has too many parameters"))?;
            compiler.chunk.emit(Instruction::LoadArgument(argument));
            compiler.emit_initialize(param)?;
        }
        compiler.compile_expression(expression)?;
        compiler.chunk.emit(Instruction::Return);
        compiler.chunk.code[enter] = Instruction::EnterScope(compiler.scopes[0].slots);
        Ok(FunctionTemplate {
            name: "<arrow>".into(),
            kind: CallableKind::Arrow,
            param_count,
            captures: compiler.capture_sources,
            strict: compiler.strict,
            is_async: flags.is_async,
            is_generator: false,
            chunk: Arc::new(compiler.chunk),
        })
    }

    /// Compiles `program`, returning an owned chunk ready for [`crate::vm::Vm`].
    pub fn compile(self, program: &Program) -> Result<Chunk, CompileError> {
        log::debug!("compiling program ({} statements)", program.body.len());
        match self.compile_program(program) {
            Ok(chunk) => {
                log::debug!(
                    "compile finished: {} instructions, {} functions, {} constants",
                    chunk.code.len(),
                    chunk.functions.len(),
                    chunk.constants.len()
                );
                if log::log_enabled!(log::Level::Trace) {
                    log::trace!("bytecode: {:?}", chunk.code);
                }
                Ok(chunk)
            }
            Err(error) => {
                log::debug!("compile failed: {}", error.message);
                Err(error)
            }
        }
    }

    fn compile_program(mut self, program: &Program) -> Result<Chunk, CompileError> {
        self.strict = has_use_strict(&program.body);
        self.collect_root_bindings(program)?;
        let root_enter = self.chunk.emit(Instruction::EnterScope(0));
        self.emit_scope_declarations(0)?;
        self.hoist_functions(&program.body)?;
        self.compile_sequence(&program.body, true)?;
        self.chunk.code[root_enter] = Instruction::EnterScope(self.scopes[0].slots);
        self.chunk.emit(Instruction::Return);
        Ok(self.chunk)
    }

    fn collect_root_bindings(&mut self, program: &Program) -> Result<(), CompileError> {
        self.collect_block_bindings(0, &program.body)?;
        for statement in &program.body {
            self.collect_vars(statement)?;
        }
        Ok(())
    }

    /// Creates the function declarations of the scope being entered before
    /// its statements run, so they can be called above their declaration, as
    /// in JavaScript.
    ///
    /// Must run after the scope's bindings are declared: each function
    /// captures the enclosing bindings by reference, so it sees locals and
    /// sibling functions initialized later. Declarations in a nested block
    /// are scoped to that block; the sloppy-mode (Annex B) copy to the
    /// enclosing function scope is modeled by
    /// [`Self::collect_block_function_var`].
    fn hoist_functions(&mut self, statements: &[Statement]) -> Result<(), CompileError> {
        for statement in statements.iter().flat_map(Statement::declaration_entries) {
            if let Statement::FunctionDeclaration {
                name,
                params,
                body,
                flags,
            } = statement
            {
                let template =
                    self.compile_function(name, CallableKind::Function, *flags, params, body)?;
                let index = self.add_function(template)?;
                self.chunk.emit(Instruction::MakeFunction(index));
                self.emit_initialize(name)?;
                self.hoisted.insert(std::ptr::from_ref(statement));
            }
        }
        Ok(())
    }

    fn add_function(&mut self, template: FunctionTemplate) -> Result<u16, CompileError> {
        self.chunk
            .add_function(template)
            .map_err(CompileError::invalid)
    }

    /// The compile-time depth of `binding` from the innermost scope.
    fn depth_of(&self, binding: Binding) -> Result<u16, CompileError> {
        u16::try_from(self.scopes.len() - 1 - binding.scope)
            .map_err(|_| CompileError::invalid("scope nesting is too deep"))
    }

    /// Stores the value on top of the stack into the declared binding `name`,
    /// popping it.
    fn emit_initialize(&mut self, name: &str) -> Result<(), CompileError> {
        let name_index = self.name(name)?;
        let binding = self
            .binding(name)
            .ok_or_else(|| CompileError::invalid(format!("unresolved declaration `{name}`")))?;
        if binding.global {
            self.chunk.emit(Instruction::InitializeGlobal {
                slot: binding.slot,
                name: name_index,
            });
        } else if let Some(index) = binding.capture {
            // A declaration that resolves to a capture cannot happen for
            // parser output; store through the capture to stay well-formed.
            self.chunk.emit(Instruction::StoreCapture {
                index,
                name: name_index,
            });
            self.chunk.emit(Instruction::Pop);
        } else {
            let depth = self.depth_of(binding)?;
            self.chunk.emit(Instruction::InitializeLocal {
                depth,
                slot: binding.slot,
                name: name_index,
            });
        }
        Ok(())
    }

    fn collect_vars(&mut self, statement: &Statement) -> Result<(), CompileError> {
        self.check_stack()?;
        match statement {
            Statement::VariableDeclaration {
                kind: VarKind::Var,
                name,
                ..
            } => {
                self.add_binding(0, name, VarKind::Var)?;
            }
            Statement::DestructuringDeclaration {
                kind: VarKind::Var,
                pattern,
                ..
            } => {
                let mut names = Vec::new();
                pattern.bound_names(&mut names);
                for name in names {
                    self.add_binding(0, name, VarKind::Var)?;
                }
            }
            Statement::Block(statements) => {
                for statement in statements.iter().flat_map(Statement::declaration_entries) {
                    self.collect_block_function_var(statement);
                    self.collect_vars(statement)?;
                }
            }
            Statement::VariableDeclarationList(statements) => {
                for statement in statements.iter().flat_map(Statement::declaration_entries) {
                    self.collect_vars(statement)?;
                }
            }
            Statement::If {
                then_branch,
                else_branch,
                ..
            } => {
                self.collect_vars(then_branch)?;
                if let Some(branch) = else_branch {
                    self.collect_vars(branch)?;
                }
            }
            Statement::While { body, .. } => self.collect_vars(body)?,
            Statement::For { init, body, .. } => {
                if let Some(init) = init {
                    self.collect_vars(init)?;
                }
                self.collect_vars(body)?;
            }
            Statement::ForOf {
                kind, name, body, ..
            }
            | Statement::ForIn {
                kind, name, body, ..
            } => {
                if *kind == VarKind::Var {
                    self.add_binding(0, name, VarKind::Var)?;
                }
                self.collect_vars(body)?;
            }
            Statement::DoWhile { body, .. } | Statement::Labeled { body, .. } => {
                self.collect_vars(body)?;
            }
            Statement::Switch { cases, .. } => {
                for case in cases {
                    for statement in &case.consequent {
                        self.collect_block_function_var(statement);
                        self.collect_vars(statement)?;
                    }
                }
            }
            Statement::Try {
                block,
                handler,
                finalizer,
            } => {
                let clause = handler.iter().flat_map(|clause| &clause.body);
                for statement in block.iter().chain(clause).chain(finalizer.iter().flatten()) {
                    self.collect_block_function_var(statement);
                    self.collect_vars(statement)?;
                }
            }
            Statement::FunctionDeclaration { .. }
            | Statement::ClassDeclaration(_)
            | Statement::Expression(_)
            | Statement::Empty
            | Statement::Return(_)
            | Statement::Throw(_)
            | Statement::Break(_)
            | Statement::Continue(_)
            | Statement::DestructuringDeclaration { .. }
            | Statement::VariableDeclaration { .. } => {}
        }
        Ok(())
    }

    /// Sloppy-mode web compatibility (Annex B.3.3): a function declared in a
    /// block also gets a `var` binding in the enclosing function or script,
    /// assigned when the declaration is evaluated, so
    /// `if (x) { function f() {} } f()` works. Skipped in strict code and
    /// when a `let`, `const`, or class of that name would conflict.
    fn collect_block_function_var(&mut self, statement: &Statement) {
        if let Statement::FunctionDeclaration { name, .. } = statement
            && !self.strict
            && self.scopes[0]
                .bindings
                .get(name)
                .is_none_or(|binding| binding.kind == VarKind::Var)
        {
            let _ = self.add_binding(0, name, VarKind::Var);
        }
    }

    /// Copies a block-scoped function declaration's value to its Annex B
    /// `var` binding (see [`Self::collect_block_function_var`]) when the
    /// declaration statement is reached.
    fn emit_block_function_var_copy(&mut self, name: &str) -> Result<(), CompileError> {
        if self.strict || self.scopes.len() < 2 {
            return Ok(());
        }
        let Some(binding) = self.scopes[0].bindings.get(name).copied() else {
            return Ok(());
        };
        if binding.kind != VarKind::Var {
            return Ok(());
        }
        self.compile_load(name)?;
        let name_index = self.name(name)?;
        if binding.global {
            self.chunk.emit(Instruction::StoreGlobal {
                slot: binding.slot,
                name: name_index,
            });
        } else {
            let depth = self.depth_of(binding)?;
            self.chunk.emit(Instruction::StoreLocal {
                depth,
                slot: binding.slot,
                name: name_index,
            });
        }
        self.chunk.emit(Instruction::Pop);
        Ok(())
    }

    fn add_binding(
        &mut self,
        scope: usize,
        name: &str,
        kind: VarKind,
    ) -> Result<Binding, CompileError> {
        if let Some(existing) = self.scopes[scope].bindings.get(name).copied() {
            if existing.kind == VarKind::Var && kind == VarKind::Var {
                return Ok(existing);
            }
            return Err(CompileError::invalid(format!("redeclaration of `{name}`")));
        }
        let slot = self.scopes[scope].slots;
        self.scopes[scope].slots = slot
            .checked_add(1)
            .ok_or_else(|| CompileError::invalid("scope has too many bindings"))?;
        let binding = Binding {
            scope,
            slot,
            kind,
            global: self.is_global_scope(scope),
            capture: None,
        };
        self.scopes[scope].bindings.insert(name.to_owned(), binding);
        Ok(binding)
    }

    fn emit_scope_declarations(&mut self, scope: usize) -> Result<(), CompileError> {
        let mut bindings: Vec<_> = self.scopes[scope]
            .bindings
            .iter()
            .map(|(name, binding)| (name.clone(), *binding))
            .collect();
        // Slot order keeps the emitted code deterministic.
        bindings.sort_by_key(|(_, binding)| binding.slot);
        for (name, binding) in bindings {
            let name = self.name(&name)?;
            if binding.global {
                self.chunk.emit(Instruction::DeclareGlobal {
                    slot: binding.slot,
                    kind: binding.kind,
                    name,
                });
            } else {
                self.chunk.emit(Instruction::DeclareLocal {
                    slot: binding.slot,
                    kind: binding.kind,
                    name,
                });
            }
        }
        Ok(())
    }

    fn enter_block(&mut self) -> Result<usize, CompileError> {
        let scope = self.scopes.len();
        self.scopes.push(Scope {
            bindings: HashMap::new(),
            slots: 0,
        });
        Ok(scope)
    }

    fn collect_block_bindings(
        &mut self,
        scope: usize,
        statements: &[Statement],
    ) -> Result<(), CompileError> {
        for statement in statements.iter().flat_map(Statement::declaration_entries) {
            match statement {
                Statement::VariableDeclaration { kind, name, .. } if *kind != VarKind::Var => {
                    self.add_binding(scope, name, *kind)?;
                }
                Statement::DestructuringDeclaration { kind, pattern, .. }
                    if *kind != VarKind::Var =>
                {
                    let mut names = Vec::new();
                    pattern.bound_names(&mut names);
                    for name in names {
                        self.add_binding(scope, name, *kind)?;
                    }
                }
                // Functions at the top of a program or function body are
                // hoisted `var`-style bindings; in a block they are lexical.
                Statement::FunctionDeclaration { name, .. } => {
                    let kind = if scope == 0 {
                        VarKind::Var
                    } else {
                        VarKind::Let
                    };
                    self.add_binding(scope, name, kind)?;
                }
                Statement::ClassDeclaration(class) => {
                    self.add_binding(scope, &class.name, VarKind::Let)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// A binding declared in this function, for initialization.
    fn binding(&self, name: &str) -> Option<Binding> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.bindings.get(name).copied())
            .or_else(|| self.captures.get(name).copied())
    }

    /// Records a new capture of `name` from `source`.
    fn add_capture(
        &mut self,
        name: &str,
        source: CaptureSource,
        kind: VarKind,
    ) -> Result<u16, CompileError> {
        let index = u16::try_from(self.capture_sources.len())
            .map_err(|_| CompileError::invalid("function captures too many bindings"))?;
        self.capture_sources.push(source);
        self.captures.insert(
            name.to_owned(),
            Binding {
                scope: 0,
                slot: 0,
                kind,
                global: false,
                capture: Some(index),
            },
        );
        Ok(index)
    }

    /// Resolves a name for reading or assignment, capturing it from the
    /// enclosing code when needed. `None` means the name is not declared in
    /// any enclosing script code and resolves at runtime.
    fn resolve(&mut self, name: &str) -> Result<Option<Binding>, CompileError> {
        if let Some(binding) = self.binding(name) {
            return Ok(Some(binding));
        }
        let Some(parent) = self.parent.as_deref_mut() else {
            return Ok(None);
        };
        Ok(match parent.lookup_for_child(name)? {
            None => None,
            Some(Outer::Global(binding)) => Some(binding),
            Some(Outer::Captured { source, kind }) => {
                let index = self.add_capture(name, source, kind)?;
                Some(Binding {
                    scope: 0,
                    slot: 0,
                    kind,
                    global: false,
                    capture: Some(index),
                })
            }
        })
    }

    fn name(&mut self, name: &str) -> Result<u16, CompileError> {
        if let Some(index) = self.name_indices.get(name) {
            return Ok(*index);
        }
        let index = u16::try_from(self.chunk.names.len())
            .map_err(|_| CompileError::invalid("binding name pool is full"))?;
        self.chunk.names.push(name.to_owned());
        self.name_indices.insert(name.to_owned(), index);
        Ok(index)
    }

    fn compile_sequence(
        &mut self,
        statements: &[Statement],
        wants_completion: bool,
    ) -> Result<bool, CompileError> {
        let mut has_value = false;
        let base = self.live;
        for statement in statements.iter().flat_map(Statement::declaration_entries) {
            self.live = base + usize::from(has_value);
            let produced = self.compile_statement(statement, true)?;
            if produced {
                if has_value {
                    self.chunk.emit(Instruction::Swap);
                    self.chunk.emit(Instruction::Pop);
                }
                has_value = true;
            }
        }
        self.live = base;
        if wants_completion {
            if !has_value {
                self.constant(Value::Undefined)?;
            }
            Ok(true)
        } else {
            if has_value {
                self.chunk.emit(Instruction::Pop);
            }
            Ok(false)
        }
    }

    fn compile_statement(
        &mut self,
        statement: &Statement,
        is_completion: bool,
    ) -> Result<bool, CompileError> {
        self.check_stack()?;
        match statement {
            Statement::Empty => {
                self.constant(Value::Undefined)?;
                if !is_completion {
                    self.chunk.emit(Instruction::Pop);
                }
                Ok(is_completion)
            }
            Statement::Expression(expression) => {
                self.compile_expression(expression)?;
                if !is_completion {
                    self.chunk.emit(Instruction::Pop);
                }
                Ok(is_completion)
            }
            Statement::VariableDeclarationList(statements) => {
                for statement in statements {
                    self.compile_statement(statement, false)?;
                }
                Ok(false)
            }
            Statement::Block(statements) => self.compile_block(statements, is_completion),
            Statement::VariableDeclaration { kind, name, init } => {
                if *kind == VarKind::Var && init.is_none() {
                    return Ok(false);
                }
                if let Some(init) = init {
                    self.compile_expression(init)?;
                } else {
                    self.constant(Value::Undefined)?;
                }
                self.emit_initialize(name)?;
                Ok(false)
            }
            Statement::DestructuringDeclaration { pattern, init, .. } => {
                self.compile_expression(init)?;
                self.compile_pattern(pattern, true)?;
                Ok(false)
            }
            Statement::If {
                condition,
                then_branch,
                else_branch,
            } => self.compile_if(condition, then_branch, else_branch, is_completion),
            Statement::While { condition, body } => {
                self.compile_while(condition, body, is_completion, None)
            }
            Statement::DoWhile { body, condition } => {
                self.compile_do_while(body, condition, is_completion, None)
            }
            Statement::For {
                init,
                condition,
                update,
                body,
            } => self.compile_for(
                init.as_deref(),
                condition.as_ref(),
                update.as_ref(),
                body,
                is_completion,
                None,
            ),
            Statement::ForOf {
                kind,
                name,
                iterable,
                body,
            } => self.compile_for_of(*kind, name, iterable, body, is_completion, None),
            Statement::ForIn {
                kind,
                name,
                object,
                body,
            } => self.compile_for_in(*kind, name, object, body, is_completion, None),
            Statement::Switch {
                discriminant,
                cases,
            } => self.compile_switch(discriminant, cases, is_completion, None),
            Statement::Labeled { label, body } => self.compile_labeled(label, body, is_completion),
            Statement::FunctionDeclaration { name, .. }
                if self.hoisted.contains(&std::ptr::from_ref(statement)) =>
            {
                // Created when its scope was entered; see `hoist_functions`.
                self.emit_block_function_var_copy(name)?;
                Ok(false)
            }
            Statement::FunctionDeclaration { .. } => Err(CompileError::unsupported(
                "function declarations outside a program, function, block, or switch body",
            )),
            Statement::ClassDeclaration(class) => {
                self.compile_class(class)?;
                Ok(false)
            }
            Statement::Throw(value) => {
                self.compile_expression(value)?;
                self.chunk.emit(Instruction::Throw);
                // Unreachable, but keeps the stack shape that callers expect.
                if is_completion {
                    self.constant(Value::Undefined)?;
                }
                Ok(is_completion)
            }
            Statement::Try {
                block,
                handler,
                finalizer,
            } => self.compile_try(block, handler.as_ref(), finalizer.as_deref(), is_completion),
            Statement::Break(label) => {
                self.compile_loop_jump(true, label.as_deref(), is_completion)
            }
            Statement::Continue(label) => {
                self.compile_loop_jump(false, label.as_deref(), is_completion)
            }
            Statement::Return(value) => {
                if self.function.is_none() {
                    return Err(CompileError::unsupported("return outside a function"));
                }
                match value {
                    Some(value) => self.compile_expression(value)?,
                    None => self.constant(Value::Undefined)?,
                }
                // The value waits on the stack while `finally` blocks run.
                self.live += 1;
                let unwound = self.unwind(0, None, None);
                self.live -= 1;
                unwound?;
                self.chunk.emit(Instruction::Return);
                // Unreachable, but keeps the stack shape that callers expect.
                if is_completion {
                    self.constant(Value::Undefined)?;
                }
                Ok(is_completion)
            }
        }
    }

    /// Compiles statements in a new lexical scope. With `is_completion` the
    /// block leaves its completion value on the stack.
    fn compile_block(
        &mut self,
        statements: &[Statement],
        is_completion: bool,
    ) -> Result<bool, CompileError> {
        let scope = self.enter_block()?;
        self.collect_block_bindings(scope, statements)?;
        // A block without declarations needs no runtime scope.
        let needs_scope = self.scopes[scope].slots > 0;
        let enter = needs_scope.then(|| self.chunk.emit(Instruction::EnterScope(0)));
        if !needs_scope {
            self.scopes.pop();
        } else {
            self.emit_scope_declarations(scope)?;
            self.hoist_functions(statements)?;
        }
        self.compile_sequence(statements, true)?;
        if let Some(enter) = enter {
            self.chunk.code[enter] = Instruction::EnterScope(self.scopes[scope].slots);
            self.chunk.emit(Instruction::ExitScope);
            self.scopes.pop();
        }
        if !is_completion {
            self.chunk.emit(Instruction::Pop);
        }
        Ok(is_completion)
    }

    fn compile_expression(&mut self, expression: &Expr) -> Result<(), CompileError> {
        self.check_stack()?;
        match expression {
            Expr::FunctionExpression {
                name,
                params,
                body,
                flags,
            } => {
                // The private recursive name lives outside the call's parameter
                // scope, so a parameter or local may shadow it.
                if let Some(name) = name {
                    let scope = self.enter_block()?;
                    self.add_binding(scope, name, VarKind::Const)?;
                    self.chunk.emit(Instruction::EnterScope(1));
                    self.emit_scope_declarations(scope)?;
                }
                let template = self.compile_function(
                    name.as_deref().unwrap_or("<anonymous>"),
                    CallableKind::Function,
                    *flags,
                    params,
                    body,
                )?;
                let index = self.add_function(template)?;
                self.chunk.emit(Instruction::MakeFunction(index));
                if let Some(name) = name {
                    self.chunk.emit(Instruction::Dup);
                    self.emit_initialize(name)?;
                    self.chunk.emit(Instruction::ExitScope);
                    self.scopes.pop();
                }
                Ok(())
            }
            Expr::ArrowFunction {
                params,
                body,
                flags,
            } => {
                let template = match body {
                    ArrowBody::Block(statements) => self.compile_function(
                        "<arrow>",
                        CallableKind::Arrow,
                        *flags,
                        params,
                        statements,
                    )?,
                    ArrowBody::Expression(expression) => {
                        self.compile_arrow_expression(params, expression, *flags)?
                    }
                };
                let index = self.add_function(template)?;
                self.chunk.emit(Instruction::MakeFunction(index));
                Ok(())
            }
            Expr::Class(class) => self.compile_class_expression(class),
            Expr::Number(value) => self.constant(Value::Number(*value)),
            Expr::String(value) => self.constant(Value::String(value.clone())),
            Expr::RegExp { pattern, flags } => {
                let pattern = self.name_constant(pattern)?;
                let flags = self.name_constant(flags)?;
                self.chunk.emit(Instruction::NewRegExp { pattern, flags });
                Ok(())
            }
            Expr::Boolean(value) => self.constant(Value::Boolean(*value)),
            Expr::Null => self.constant(Value::Null),
            Expr::Undefined => self.constant(Value::Undefined),
            Expr::Unary { operator, operand } => self.compile_unary(*operator, operand),
            Expr::Binary {
                left,
                operator,
                right,
            } => {
                self.compile_expression(left)?;
                self.compile_expression(right)?;
                self.chunk.emit(Instruction::Binary(*operator));
                Ok(())
            }
            Expr::Logical {
                left,
                operator,
                right,
            } => self.compile_logical(left, *operator, right),
            Expr::Identifier(name) => self.compile_load(name),
            Expr::Assign { name, value } => {
                self.compile_expression(value)?;
                self.compile_store(name)
            }
            Expr::This => {
                self.chunk.emit(Instruction::LoadThis);
                Ok(())
            }
            Expr::NewTarget => {
                self.chunk.emit(Instruction::LoadNewTarget);
                Ok(())
            }
            Expr::ArgumentsFrom(index) => {
                self.chunk.emit(Instruction::LoadArgumentsFrom(*index));
                Ok(())
            }
            Expr::Call {
                callee,
                arguments,
                position,
            } => {
                self.compile_call(callee, arguments)?;
                self.mark(*position);
                Ok(())
            }
            Expr::New {
                callee,
                arguments,
                position,
            } => {
                self.compile_new(callee, arguments)?;
                self.mark(*position);
                Ok(())
            }
            Expr::SuperCall { arguments } => self.compile_super_call(arguments),
            Expr::SuperMember { name } => {
                self.require_super()?;
                let index = self.name_constant(name)?;
                self.chunk.emit(Instruction::LoadSuperProperty(index));
                Ok(())
            }
            Expr::SuperComputedMember(key) => {
                self.require_super()?;
                self.compile_expression(key)?;
                self.chunk.emit(Instruction::LoadSuperComputedProperty);
                Ok(())
            }
            Expr::Member {
                object,
                property,
                position,
            } => {
                self.compile_expression(object)?;
                match property {
                    MemberProperty::Named(name) => {
                        let index = self.name_constant(name)?;
                        self.chunk.emit(Instruction::LoadProperty(index));
                    }
                    MemberProperty::Computed(key) => {
                        self.compile_expression(key)?;
                        self.chunk.emit(Instruction::LoadComputedProperty);
                    }
                }
                self.mark(*position);
                Ok(())
            }
            Expr::MemberAssign {
                object,
                property,
                value,
            } => {
                self.compile_expression(object)?;
                match property {
                    MemberProperty::Named(name) => {
                        let index = self.name_constant(name)?;
                        self.compile_expression(value)?;
                        self.chunk.emit(Instruction::StoreProperty(index));
                    }
                    MemberProperty::Computed(key) => {
                        self.compile_expression(key)?;
                        self.compile_expression(value)?;
                        self.chunk.emit(Instruction::StoreComputedProperty);
                    }
                }
                Ok(())
            }
            Expr::Object(properties) => {
                self.chunk.emit(Instruction::NewObject);
                for property in properties {
                    if property.kind != ObjectPropertyKind::Value {
                        let name = match &property.key {
                            PropertyKey::Named(name) => self.name_constant(name)?,
                            PropertyKey::Computed(key) => {
                                self.compile_expression(key)?;
                                u16::MAX
                            }
                            PropertyKey::Spread => {
                                return Err(CompileError::unsupported("spread accessors"));
                            }
                        };
                        self.compile_expression(&property.value)?;
                        self.chunk.emit(Instruction::DefineObjectAccessor {
                            name,
                            is_setter: property.kind == ObjectPropertyKind::Setter,
                        });
                        continue;
                    }
                    match &property.key {
                        PropertyKey::Named(name) => {
                            let index = self.name_constant(name)?;
                            self.compile_expression(&property.value)?;
                            self.chunk.emit(Instruction::DefineProperty(index));
                        }
                        PropertyKey::Computed(key) => {
                            self.compile_expression(key)?;
                            self.compile_expression(&property.value)?;
                            self.chunk.emit(Instruction::DefineComputedProperty);
                        }
                        PropertyKey::Spread => {
                            self.compile_expression(&property.value)?;
                            self.chunk.emit(Instruction::SpreadProperties);
                        }
                    }
                }
                Ok(())
            }
            Expr::Array(elements) => self.compile_array(elements),
            Expr::Conditional {
                test,
                consequent,
                alternate,
            } => self.compile_conditional(test, consequent, alternate),
            Expr::Sequence(operands) => self.compile_comma(operands),
            Expr::Template {
                quasis,
                expressions,
            } => self.compile_template(quasis, expressions),
            Expr::TaggedTemplate {
                tag,
                quasis,
                raws,
                expressions,
            } => self.compile_tagged_template(tag, quasis, raws, expressions),
            Expr::Update {
                target,
                operator,
                prefix,
            } => self.compile_update(target, *operator, *prefix),
            Expr::CompoundAssign {
                target,
                operator,
                value,
            } => self.compile_compound(target, *operator, value),
            Expr::Delete(operand) => self.compile_delete(operand),
            Expr::OptionalChain(chain) => self.compile_optional_chain(chain),
            Expr::OptionalMember { object, property } => {
                self.compile_optional_member(object, property)
            }
            Expr::OptionalCall { callee, arguments } => {
                self.compile_optional_call(callee, arguments)
            }
            Expr::DestructuringAssign { pattern, value } => {
                self.compile_expression(value)?;
                self.chunk.emit(Instruction::Dup);
                self.compile_pattern(pattern, false)
            }
            Expr::Await(operand) => {
                if !self.flags.is_async {
                    return Err(CompileError::invalid(
                        "`await` is only valid in async functions",
                    ));
                }
                self.compile_expression(operand)?;
                self.chunk.emit(Instruction::Await);
                Ok(())
            }
            Expr::Yield { argument, delegate } => {
                self.compile_yield(argument.as_deref(), *delegate)
            }
            Expr::Spread(_) => Err(CompileError::invalid(
                "spread is only valid in an array, call, or object literal",
            )),
        }
    }

    /// Lowers `yield value` and `yield* iterable`.
    fn compile_yield(
        &mut self,
        argument: Option<&Expr>,
        delegate: bool,
    ) -> Result<(), CompileError> {
        if !self.flags.is_generator {
            return Err(CompileError::invalid(
                "`yield` is only valid in generator functions",
            ));
        }
        match argument {
            Some(argument) => self.compile_expression(argument)?,
            None => self.constant(Value::Undefined)?,
        }
        if !delegate {
            self.chunk.emit(Instruction::Yield);
            return Ok(());
        }
        // [iterator, received] -> next(received) -> yield each value.
        self.chunk.emit(Instruction::GetIterator);
        self.constant(Value::Undefined)?;
        let step = self.chunk.current_offset();
        let done = self.emit_placeholder(Instruction::DelegateNext(usize::MAX))?;
        self.chunk.emit(Instruction::Yield);
        self.chunk.emit(Instruction::Jump(step));
        self.patch(done)
    }

    fn require_super(&self) -> Result<(), CompileError> {
        match self.function {
            Some(kind) if kind != CallableKind::Function => Ok(()),
            _ => Err(CompileError::invalid(
                "`super` is only valid inside a class method",
            )),
        }
    }

    fn compile_arguments(&mut self, arguments: &[Expr]) -> Result<u16, CompileError> {
        for argument in arguments {
            self.compile_expression(argument)?;
        }
        u16::try_from(arguments.len())
            .map_err(|_| CompileError::invalid("call has too many arguments"))
    }

    /// Adds a property name to the constant pool and returns its index.
    fn name_constant(&mut self, name: &str) -> Result<u16, CompileError> {
        if let Some(index) = self.string_constants.get(name) {
            return Ok(*index);
        }
        let index = self
            .chunk
            .add_constant(Value::String(name.to_owned()))
            .map_err(CompileError::invalid)?;
        self.string_constants.insert(name.to_owned(), index);
        Ok(index)
    }

    fn ensure_implicit_arguments(&mut self, name: &str) -> Result<(), CompileError> {
        if name == "arguments"
            && self
                .function
                .is_some_and(|kind| kind != CallableKind::Arrow)
            && !self.scopes[0].bindings.contains_key(name)
        {
            let binding = self.add_binding(0, name, VarKind::Var)?;
            self.implicit_arguments = Some(binding);
        }
        Ok(())
    }

    fn compile_load(&mut self, name: &str) -> Result<(), CompileError> {
        self.ensure_implicit_arguments(name)?;
        let name_index = self.name(name)?;
        let Some(binding) = self.resolve(name)? else {
            self.chunk
                .emit(Instruction::LoadUnresolved { name: name_index });
            return Ok(());
        };
        if binding.global {
            self.chunk.emit(Instruction::LoadGlobal {
                slot: binding.slot,
                name: name_index,
            });
        } else if let Some(index) = binding.capture {
            self.chunk.emit(Instruction::LoadCapture {
                index,
                name: name_index,
            });
        } else {
            let depth = self.depth_of(binding)?;
            self.chunk.emit(Instruction::LoadLocal {
                depth,
                slot: binding.slot,
                name: name_index,
            });
        }
        Ok(())
    }

    fn compile_store(&mut self, name: &str) -> Result<(), CompileError> {
        self.ensure_implicit_arguments(name)?;
        let name_index = self.name(name)?;
        let Some(binding) = self.resolve(name)? else {
            self.chunk
                .emit(Instruction::StoreUnresolved { name: name_index });
            return Ok(());
        };
        if binding.global {
            self.chunk.emit(Instruction::StoreGlobal {
                slot: binding.slot,
                name: name_index,
            });
        } else if let Some(index) = binding.capture {
            self.chunk.emit(Instruction::StoreCapture {
                index,
                name: name_index,
            });
        } else {
            let depth = self.depth_of(binding)?;
            self.chunk.emit(Instruction::StoreLocal {
                depth,
                slot: binding.slot,
                name: name_index,
            });
        }
        Ok(())
    }

    fn constant(&mut self, value: Value) -> Result<(), CompileError> {
        let index = match &value {
            Value::String(text) => self.name_constant(text)?,
            Value::Number(number) => match self.number_constants.get(&number.to_bits()) {
                Some(index) => *index,
                None => {
                    let bits = number.to_bits();
                    let index = self
                        .chunk
                        .add_constant(value)
                        .map_err(CompileError::invalid)?;
                    self.number_constants.insert(bits, index);
                    index
                }
            },
            Value::Undefined => match self.undefined_constant {
                Some(index) => index,
                None => {
                    let index = self
                        .chunk
                        .add_constant(value)
                        .map_err(CompileError::invalid)?;
                    self.undefined_constant = Some(index);
                    index
                }
            },
            _ => self
                .chunk
                .add_constant(value)
                .map_err(CompileError::invalid)?,
        };
        self.chunk.emit(Instruction::Constant(index));
        Ok(())
    }
}

impl Enclosing for Compiler<'_> {
    fn lookup_for_child(&mut self, name: &str) -> Result<Option<Outer>, CompileError> {
        // An arrow's `arguments` is its enclosing function's.
        self.ensure_implicit_arguments(name)?;
        let innermost = self.scopes.len() - 1;
        for (index, scope) in self.scopes.iter().enumerate().rev() {
            if let Some(binding) = scope.bindings.get(name) {
                if binding.global {
                    return Ok(Some(Outer::Global(*binding)));
                }
                let depth = u16::try_from(innermost - index)
                    .map_err(|_| CompileError::invalid("scope nesting is too deep"))?;
                return Ok(Some(Outer::Captured {
                    source: CaptureSource::Local {
                        depth,
                        slot: binding.slot,
                    },
                    kind: binding.kind,
                }));
            }
        }
        if let Some(binding) = self.captures.get(name) {
            return Ok(Some(Outer::Captured {
                source: CaptureSource::Capture {
                    index: binding.capture.expect("captured binding has an index"),
                },
                kind: binding.kind,
            }));
        }
        let Some(parent) = self.parent.as_deref_mut() else {
            return Ok(None);
        };
        Ok(match parent.lookup_for_child(name)? {
            Some(Outer::Captured { source, kind }) => {
                let index = self.add_capture(name, source, kind)?;
                Some(Outer::Captured {
                    source: CaptureSource::Capture { index },
                    kind,
                })
            }
            other => other,
        })
    }
}

/// Deletes `count` instructions at `at`, none of which is a jump target,
/// moving every later jump target back accordingly.
fn remove_instructions(chunk: &mut Chunk, at: usize, count: usize) {
    chunk.code.drain(at..at + count);
    chunk.remove_locations(at, count);
    for instruction in &mut chunk.code {
        if let Instruction::Jump(target)
        | Instruction::JumpIfFalse(target)
        | Instruction::JumpIfTrue(target)
        | Instruction::JumpIfNullish(target)
        | Instruction::IteratorNext(target)
        | Instruction::DelegateNext(target)
        | Instruction::EnterTry(target) = instruction
            && *target > at
        {
            *target -= count;
        }
    }
}

/// Whether a program or function body's directive prologue contains
/// `"use strict"`.
fn has_use_strict(body: &[Statement]) -> bool {
    body.iter()
        .map_while(|statement| match statement {
            Statement::Expression(Expr::String(directive)) => Some(directive),
            _ => None,
        })
        .any(|directive| directive == "use strict")
}

impl Default for Compiler<'static> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod stack_safety_tests {
    use super::*;
    use crate::ast::UnaryOperator;
    use crate::stack::with_budget;

    #[test]
    fn exhausted_stack_budget_fails_compilation_with_a_limit_error() {
        let program = Program {
            body: vec![Statement::Expression(Expr::Number(1.0))],
        };
        // Budget 0 makes the first guarded recursive step report a limit error
        // instead of continuing to lower the tree.
        let error = with_budget(0, || {
            Compiler::new()
                .compile(&program)
                .expect_err("a zero stack budget must stop compilation")
        });
        assert!(error.is_limit(), "{error}");
        assert_eq!(error.message, "Maximum call stack size exceeded");
    }

    #[test]
    fn nested_expressions_on_the_engine_stack_do_not_abort() {
        let mut expression = Expr::Number(1.0);
        for _ in 0..2_000 {
            expression = Expr::Unary {
                operator: UnaryOperator::Negate,
                operand: Box::new(expression),
            };
        }
        let program = Program {
            body: vec![Statement::Expression(expression)],
        };
        // `bytecode::compile` uses the engine thread. The result may be Ok or a
        // limit error; the process must not abort from a native overflow.
        let result = crate::bytecode::compile(&program);
        assert!(
            result.is_ok() || result.as_ref().is_err_and(CompileError::is_limit),
            "{result:?}"
        );
    }
}
