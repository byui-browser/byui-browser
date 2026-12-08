//! AST-to-bytecode compiler.

use super::{CallableKind, CaptureSource, Chunk, FunctionTemplate, Instruction};
use crate::Value;
use crate::ast::{
    ArrowBody, ClassDefinition, ClassMember, Expr, MemberProperty, ObjectPropertyKind, Program,
    PropertyKey, Statement, VarKind,
};
use crate::stack::StackGuard;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::rc::Rc;
use std::sync::Arc;

#[path = "control_flow.rs"]
mod control_flow;
#[path = "expressions.rs"]
mod expressions;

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
#[derive(Debug)]
pub struct Compiler {
    chunk: Chunk,
    scopes: Vec<Scope>,
    /// `None` for the top-level program, otherwise the kind of function being
    /// compiled. Scope 0 is the global scope only when this is `None`.
    function: Option<CallableKind>,
    /// Top-level bindings, visible from every function body.
    globals: HashMap<String, Binding>,
    /// Captured bindings available to this function.
    captures: HashMap<String, Binding>,
    /// Names from enclosing non-global scopes, used to reject captures by
    /// legacy function and method bodies.
    enclosing: HashSet<String>,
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
    /// Their statements compile to nothing where they appear; any other
    /// function declaration (for example one in a `switch` case) is
    /// unsupported. Keyed by address because the AST outlives compilation.
    hoisted: HashSet<*const Statement>,
    /// Whether the code being compiled is strict-mode code.
    strict: bool,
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
        /// Break jumps.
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

impl Compiler {
    /// Creates a compiler with an empty constant pool and instruction stream.
    pub fn new() -> Self {
        Self {
            chunk: Chunk::new(),
            scopes: vec![Scope {
                bindings: HashMap::new(),
                slots: 0,
            }],
            function: None,
            globals: HashMap::new(),
            captures: HashMap::new(),
            enclosing: HashSet::new(),
            capture_sources: Vec::new(),
            live: 0,
            control: Vec::new(),
            optional_exits: Vec::new(),
            stack: StackGuard::new(),
            implicit_arguments: None,
            hoisted: HashSet::new(),
            strict: false,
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

    /// Creates the compiler for a function body nested in this compiler's code.
    fn child(&self, kind: CallableKind) -> Self {
        self.child_with_captures(kind, kind == CallableKind::Arrow)
    }

    fn child_with_captures(&self, kind: CallableKind, capture_locals: bool) -> Self {
        let mut enclosing = self.enclosing.clone();
        for (scope_index, scope) in self.scopes.iter().enumerate() {
            if !self.is_global_scope(scope_index) {
                enclosing.extend(scope.bindings.keys().cloned());
            }
        }
        let mut captures = HashMap::new();
        let mut capture_sources = Vec::new();
        for (scope_index, scope) in self.scopes.iter().enumerate().rev() {
            if !capture_locals {
                break;
            }
            if self.is_global_scope(scope_index) {
                continue;
            }
            for (name, binding) in &scope.bindings {
                if captures.contains_key(name) {
                    continue;
                }
                let index = u16::try_from(capture_sources.len()).unwrap();
                capture_sources.push(CaptureSource::Local {
                    depth: u16::try_from(self.scopes.len() - 1 - scope_index).unwrap(),
                    slot: binding.slot,
                });
                captures.insert(
                    name.clone(),
                    Binding {
                        scope: 0,
                        slot: 0,
                        kind: binding.kind,
                        global: false,
                        capture: Some(index),
                    },
                );
            }
        }
        if capture_locals {
            for (name, binding) in &self.captures {
                if captures.contains_key(name) {
                    continue;
                }
                let index = u16::try_from(capture_sources.len()).unwrap();
                capture_sources.push(CaptureSource::Capture {
                    index: binding.capture.expect("captured binding has an index"),
                });
                captures.insert(
                    name.clone(),
                    Binding {
                        capture: Some(index),
                        ..*binding
                    },
                );
            }
        }
        let globals = if self.function.is_none() {
            self.scopes[0].bindings.clone()
        } else {
            self.globals.clone()
        };
        Self {
            chunk: Chunk::new(),
            scopes: vec![Scope {
                bindings: HashMap::new(),
                slots: 0,
            }],
            function: Some(kind),
            globals,
            captures,
            capture_sources,
            enclosing,
            live: 0,
            control: Vec::new(),
            optional_exits: Vec::new(),
            // Keep measuring from the outer compile entry so nested functions
            // share one stack budget instead of resetting it per body.
            stack: self.stack,
            implicit_arguments: None,
            hoisted: HashSet::new(),
            strict: self.strict,
        }
    }

    /// Whether `scope` is the program's global scope.
    fn is_global_scope(&self, scope: usize) -> bool {
        scope == 0 && self.function.is_none()
    }

    /// Compiles one function or method body into a template.
    fn compile_function(
        &self,
        name: &str,
        kind: CallableKind,
        params: &[String],
        body: &[Statement],
    ) -> Result<FunctionTemplate, CompileError> {
        self.compile_function_with_captures(name, kind, params, body, kind == CallableKind::Arrow)
    }

    fn compile_function_with_captures(
        &self,
        name: &str,
        kind: CallableKind,
        params: &[String],
        body: &[Statement],
        capture_locals: bool,
    ) -> Result<FunctionTemplate, CompileError> {
        let too_many = || CompileError {
            message: "function has too many parameters".into(),
            unsupported: false,
            location: None,
        };
        let param_count = u16::try_from(params.len()).map_err(|_| too_many())?;
        log::trace!("compiling function `{name}` ({} params)", params.len());
        let mut compiler = self.child_with_captures(kind, capture_locals);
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
            let argument = u16::try_from(position).map_err(|_| too_many())?;
            compiler.chunk.emit(Instruction::LoadArgument(argument));
            compiler.emit_initialize(param)?;
        }
        // Declarations replace a parameter of the same name, as in JavaScript.
        compiler.hoist_functions(body)?;
        let body_start = compiler.chunk.code.len();
        compiler.compile_sequence(body, false)?;
        if let Some(binding) = compiler.implicit_arguments {
            let name = compiler.name("arguments")?;
            compiler.chunk.code.splice(
                body_start..body_start,
                [
                    Instruction::DeclareLocal {
                        slot: binding.slot,
                        kind: VarKind::Var,
                        name,
                    },
                    Instruction::LoadArguments,
                    Instruction::InitializeLocal {
                        depth: 0,
                        slot: binding.slot,
                        name,
                    },
                ],
            );
        }
        compiler.chunk.code[enter] = Instruction::EnterScope(compiler.scopes[0].slots);
        compiler.constant(Value::Undefined)?;
        compiler.chunk.emit(Instruction::Return);
        Ok(FunctionTemplate {
            name: name.to_owned(),
            kind,
            param_count,
            captures: compiler.capture_sources,
            strict: compiler.strict,
            chunk: Arc::new(compiler.chunk),
        })
    }

    /// Compiles an expression-bodied arrow, whose final expression is its return value.
    fn compile_arrow_expression(
        &self,
        params: &[String],
        expression: &Expr,
    ) -> Result<FunctionTemplate, CompileError> {
        let too_many = || CompileError {
            message: "function has too many parameters".into(),
            unsupported: false,
            location: None,
        };
        let param_count = u16::try_from(params.len()).map_err(|_| too_many())?;
        let mut compiler = self.child(CallableKind::Arrow);
        for param in params {
            compiler.add_binding(0, param, VarKind::Var)?;
        }
        let enter = compiler.chunk.emit(Instruction::EnterScope(0));
        for (position, param) in params.iter().enumerate() {
            let argument = u16::try_from(position).map_err(|_| too_many())?;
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
    /// enclosing function scope is not modeled.
    fn hoist_functions(&mut self, statements: &[Statement]) -> Result<(), CompileError> {
        for statement in statements.iter().flat_map(Statement::declaration_entries) {
            if let Statement::FunctionDeclaration { name, params, body } = statement {
                let template = self.compile_function_with_captures(
                    name,
                    CallableKind::Function,
                    params,
                    body,
                    true,
                )?;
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
            .map_err(|message| CompileError {
                message: message.into(),
                unsupported: false,
                location: None,
            })
    }

    /// Stores the value on top of the stack into the declared binding `name`,
    /// popping it.
    fn emit_initialize(&mut self, name: &str) -> Result<(), CompileError> {
        let name_index = self.name(name)?;
        let binding = self.binding(name).ok_or_else(|| CompileError {
            message: format!("unresolved declaration `{name}`"),
            unsupported: false,
            location: None,
        })?;
        if binding.global {
            self.chunk.emit(Instruction::InitializeGlobal {
                slot: binding.slot,
                name: name_index,
            });
        } else {
            let depth =
                u16::try_from(self.scopes.len() - 1 - binding.scope).map_err(|_| CompileError {
                    message: "scope nesting is too deep".into(),
                    unsupported: false,
                    location: None,
                })?;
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
            Statement::DoWhile { body, .. }
            | Statement::ForOf { body, .. }
            | Statement::ForIn { body, .. }
            | Statement::Labeled { body, .. } => self.collect_vars(body)?,
            Statement::Switch { cases, .. } => {
                for case in cases {
                    for statement in &case.consequent {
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
            let depth = u16::try_from(self.scopes.len() - 1).map_err(|_| CompileError {
                message: "scope nesting is too deep".into(),
                unsupported: false,
                location: None,
            })?;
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
            return Err(CompileError {
                message: format!("redeclaration of `{name}`"),
                unsupported: false,
                location: None,
            });
        }
        let slot = self.scopes[scope].slots;
        self.scopes[scope].slots = slot.checked_add(1).ok_or_else(|| CompileError {
            message: "scope has too many bindings".into(),
            unsupported: false,
            location: None,
        })?;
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
        let bindings: Vec<_> = self.scopes[scope]
            .bindings
            .iter()
            .map(|(name, binding)| (name.clone(), *binding))
            .collect();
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

    fn binding(&self, name: &str) -> Option<Binding> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.bindings.get(name).copied())
            .or_else(|| self.captures.get(name).copied())
            .or_else(|| self.globals.get(name).copied())
    }

    /// Resolves a name for reading or assignment, including closure captures.
    fn resolve(&self, name: &str) -> Result<Option<Binding>, CompileError> {
        let own = self
            .scopes
            .iter()
            .rev()
            .find_map(|scope| scope.bindings.get(name).copied());
        if own.is_none()
            && !self.captures.contains_key(name)
            && self.function != Some(CallableKind::Arrow)
            && self.enclosing.contains(name)
        {
            return Err(CompileError::unsupported(&format!(
                "functions that capture the enclosing local `{name}`"
            )));
        }
        Ok(own
            .or_else(|| self.captures.get(name).copied())
            .or_else(|| self.globals.get(name).copied()))
    }

    fn name(&mut self, name: &str) -> Result<u16, CompileError> {
        self.chunk.add_name(name).map_err(|message| CompileError {
            message: message.into(),
            unsupported: false,
            location: None,
        })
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
                "function declarations outside a program, function, or block body",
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
        let enter = self.chunk.emit(Instruction::EnterScope(0));
        self.emit_scope_declarations(scope)?;
        self.hoist_functions(statements)?;
        self.compile_sequence(statements, true)?;
        self.chunk.code[enter] = Instruction::EnterScope(self.scopes[scope].slots);
        self.chunk.emit(Instruction::ExitScope);
        self.scopes.pop();
        if !is_completion {
            self.chunk.emit(Instruction::Pop);
        }
        Ok(is_completion)
    }

    fn compile_expression(&mut self, expression: &Expr) -> Result<(), CompileError> {
        self.check_stack()?;
        match expression {
            Expr::FunctionExpression { name, params, body } => {
                // The private recursive name lives outside the call's parameter
                // scope, so a parameter or local may shadow it.
                if let Some(name) = name {
                    let scope = self.enter_block()?;
                    self.add_binding(scope, name, VarKind::Const)?;
                    self.chunk.emit(Instruction::EnterScope(1));
                    self.emit_scope_declarations(scope)?;
                }
                let template = self.compile_function_with_captures(
                    name.as_deref().unwrap_or("<anonymous>"),
                    CallableKind::Function,
                    params,
                    body,
                    true,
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
            Expr::ArrowFunction { params, body } => {
                let template = match body {
                    ArrowBody::Block(statements) => {
                        self.compile_function("<arrow>", CallableKind::Arrow, params, statements)?
                    }
                    ArrowBody::Expression(expression) => {
                        self.compile_arrow_expression(params, expression)?
                    }
                };
                let index = self.add_function(template)?;
                self.chunk.emit(Instruction::MakeFunction(index));
                Ok(())
            }
            Expr::Class(class) => self.compile_class_value(class),
            Expr::Number(value) => self.constant(Value::Number(*value)),
            Expr::String(value) => self.constant(Value::String(value.clone())),
            Expr::RegExp { pattern, flags } => {
                let pattern = self
                    .chunk
                    .add_constant(Value::String(pattern.clone()))
                    .map_err(|message| CompileError {
                        message: message.into(),
                        unsupported: false,
                        location: None,
                    })?;
                let flags = self
                    .chunk
                    .add_constant(Value::String(flags.clone()))
                    .map_err(|message| CompileError {
                        message: message.into(),
                        unsupported: false,
                        location: None,
                    })?;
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
            Expr::Call { callee, arguments } => self.compile_call(callee, arguments),
            Expr::New { callee, arguments } => self.compile_new(callee, arguments),
            Expr::SuperCall { arguments } => {
                if self.function != Some(CallableKind::DerivedConstructor) {
                    return Err(CompileError {
                        message: "`super(...)` is only valid in a derived class constructor".into(),
                        unsupported: false,
                        location: None,
                    });
                }
                let count = self.compile_arguments(arguments)?;
                self.chunk.emit(Instruction::SuperCall(count));
                Ok(())
            }
            Expr::SuperMember { name } => {
                self.require_super()?;
                let index = self.name_constant(name)?;
                self.chunk.emit(Instruction::LoadSuperProperty(index));
                Ok(())
            }
            Expr::Member { object, property } => {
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
            Expr::Spread(_) => Err(CompileError {
                message: "spread is only valid in an array, call, or object literal".into(),
                unsupported: false,
                location: None,
            }),
        }
    }

    fn require_super(&self) -> Result<(), CompileError> {
        match self.function {
            Some(kind) if kind != CallableKind::Function => Ok(()),
            _ => Err(CompileError {
                message: "`super` is only valid inside a class method".into(),
                unsupported: false,
                location: None,
            }),
        }
    }

    fn compile_arguments(&mut self, arguments: &[Expr]) -> Result<u16, CompileError> {
        for argument in arguments {
            self.compile_expression(argument)?;
        }
        u16::try_from(arguments.len()).map_err(|_| CompileError {
            message: "call has too many arguments".into(),
            unsupported: false,
            location: None,
        })
    }

    /// Lowers a class declaration: the optional superclass value, the
    /// constructor, each method, then the binding the class is stored in.
    fn compile_class(&mut self, class: &ClassDefinition) -> Result<(), CompileError> {
        self.compile_class_value(class)?;
        self.emit_initialize(&class.name)
    }

    fn compile_class_value(&mut self, class: &ClassDefinition) -> Result<(), CompileError> {
        let has_superclass = class.superclass.is_some();
        if let Some(superclass) = &class.superclass {
            self.compile_expression(superclass)?;
        }
        let (kind, params, body) = match (&class.constructor, has_superclass) {
            (Some(method), true) => (
                CallableKind::DerivedConstructor,
                &method.params[..],
                &method.body[..],
            ),
            (Some(method), false) => (
                CallableKind::BaseConstructor,
                &method.params[..],
                &method.body[..],
            ),
            (None, true) => (CallableKind::DefaultDerivedConstructor, &[][..], &[][..]),
            (None, false) => (CallableKind::BaseConstructor, &[][..], &[][..]),
        };
        let mut constructor_body = body.to_vec();
        let field_initializers = class
            .instance_fields
            .iter()
            .map(|field| {
                Ok(Statement::Expression(Expr::MemberAssign {
                    object: Box::new(Expr::This),
                    property: match &field.key {
                        PropertyKey::Named(name) => MemberProperty::Named(name.clone()),
                        PropertyKey::Computed(key) => MemberProperty::Computed(key.clone()),
                        PropertyKey::Spread => {
                            return Err(CompileError::unsupported("spread class member names"));
                        }
                    },
                    value: Box::new(field.initializer.clone().unwrap_or(Expr::Undefined)),
                }))
            })
            .collect::<Result<Vec<_>, CompileError>>()?;
        if has_superclass {
            let position = constructor_body
                .iter()
                .position(|statement| {
                    matches!(statement, Statement::Expression(Expr::SuperCall { .. }))
                })
                .map(|index| index + 1)
                .unwrap_or(0);
            constructor_body.splice(position..position, field_initializers);
        } else {
            constructor_body.splice(0..0, field_initializers);
        }
        let template = self.compile_function(&class.name, kind, params, &constructor_body)?;
        let function = self.add_function(template)?;
        self.chunk.emit(Instruction::DefineClass {
            function,
            has_superclass,
        });
        for member in &class.member_order {
            let ClassMember::Method(method) = member else {
                if let ClassMember::Field(field) = member
                    && class
                        .static_fields
                        .iter()
                        .any(|candidate| candidate == field)
                {
                    if let PropertyKey::Computed(key) = &field.key {
                        self.compile_expression(key)?;
                    }
                    self.compile_expression(
                        field.initializer.as_ref().unwrap_or(&Expr::Undefined),
                    )?;
                    match &field.key {
                        PropertyKey::Named(name) => {
                            let name = self.name_constant(name)?;
                            self.chunk.emit(Instruction::DefineStaticField(name));
                        }
                        PropertyKey::Computed(_) => {
                            self.chunk.emit(Instruction::DefineComputedStaticField);
                        }
                        PropertyKey::Spread => {
                            return Err(CompileError::unsupported("spread class member names"));
                        }
                    }
                }
                continue;
            };
            let template = self.compile_function(
                &Self::method_name(&method.key),
                CallableKind::Method,
                &method.params,
                &method.body,
            )?;
            let function = self.add_function(template)?;
            let name = match &method.key {
                PropertyKey::Named(name) => Some(self.name_constant(name)?),
                PropertyKey::Computed(key) => {
                    self.compile_expression(key)?;
                    None
                }
                PropertyKey::Spread => {
                    return Err(CompileError::unsupported("spread class member names"));
                }
            };
            self.chunk.emit(match (method.kind, name) {
                (crate::ast::MethodKind::Method, Some(name)) if method.is_static => {
                    Instruction::DefineStaticMethod { function, name }
                }
                (crate::ast::MethodKind::Method, Some(name)) => {
                    Instruction::DefineMethod { function, name }
                }
                (crate::ast::MethodKind::Method, None) => Instruction::DefineComputedMethod {
                    function,
                    is_static: method.is_static,
                },
                (kind, name) => Instruction::DefineAccessor {
                    function,
                    name: name.unwrap_or(u16::MAX),
                    is_setter: kind == crate::ast::MethodKind::Setter,
                    is_static: method.is_static,
                },
            });
        }
        Ok(())
    }

    fn method_name(key: &PropertyKey) -> String {
        match key {
            PropertyKey::Named(name) => name.clone(),
            _ => "<computed method>".into(),
        }
    }

    /// Adds a property name to the constant pool and returns its index.
    fn name_constant(&mut self, name: &str) -> Result<u16, CompileError> {
        self.chunk
            .add_constant(Value::String(name.to_owned()))
            .map_err(|message| CompileError {
                message: message.into(),
                unsupported: false,
                location: None,
            })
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
            let depth =
                u16::try_from(self.scopes.len() - 1 - binding.scope).map_err(|_| CompileError {
                    message: "scope nesting is too deep".into(),
                    unsupported: false,
                    location: None,
                })?;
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
            let depth =
                u16::try_from(self.scopes.len() - 1 - binding.scope).map_err(|_| CompileError {
                    message: "scope nesting is too deep".into(),
                    unsupported: false,
                    location: None,
                })?;
            self.chunk.emit(Instruction::StoreLocal {
                depth,
                slot: binding.slot,
                name: name_index,
            });
        }
        Ok(())
    }

    fn constant(&mut self, value: Value) -> Result<(), CompileError> {
        let index = self
            .chunk
            .add_constant(value)
            .map_err(|message| CompileError {
                message: message.into(),
                unsupported: false,
                location: None,
            })?;
        self.chunk.emit(Instruction::Constant(index));
        Ok(())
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

impl Default for Compiler {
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
