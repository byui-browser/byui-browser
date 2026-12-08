//! Stack-based virtual machine for executing compiled JavaScript bytecode.
//!
//! The VM keeps one operand stack shared by all calls. Each call gets a
//! frame with its own lexical scopes, receiver, and arguments; the frame
//! of the caller is saved while a callee runs. Top-level bindings live in the
//! outermost frame's first scope and are reachable from every frame.

use crate::ast::UnaryOperator;
use crate::bytecode::{CallableKind, Chunk, FunctionTemplate, Instruction, IterationKind};
use crate::runtime::intrinsics::{get_value_property, set_value_property};
use crate::runtime::{
    BytecodeCapture, ExecutionLimits, array_len, binary, builtins, copy_data_properties,
    delete_property, get_array_property, is_nullish, is_truthy, set_array_property, spread_values,
    to_property_key, unary,
};
use crate::{Function, JsError, JsErrorCategory, JsResult, Object, Value};
use std::sync::{Arc, Mutex};

mod coroutine;
mod osr;
mod resume;
mod tier;

use tier::Profiled;

/// Executes a [`Chunk`] using an owned operand stack.
#[derive(Default)]
pub struct Vm {
    stack: Vec<Value>,
    /// The running frame.
    frame: Frame,
    /// Suspended frames of the active callers, outermost first.
    callers: Vec<Frame>,
    /// Active exception handlers, innermost last. Each was registered by an
    /// `EnterTry` of the frame at `frame_depth` and has not been left yet.
    handlers: Vec<Handler>,
    steps_remaining: u64,
    loop_iterations_remaining: u64,
    call_depth_limit: usize,
    globals: Option<crate::runtime::GlobalState>,
    persistent_globals: bool,
    /// Tier policy, code cache, and backend; survives across executions.
    jit: Option<crate::jit::JitEngine>,
    /// Top-level loop accounting for the current execution, present only
    /// while a profiling engine with loop OSR enabled is attached. Dropped
    /// with the execution so no chunk outlives it.
    osr: Option<crate::jit::OsrSession>,
    /// Set by `Yield` or `Await` when the coroutine frame at the bottom of
    /// this VM suspends: why, and the instruction to resume at.
    suspended: Option<(coroutine::Suspend, usize)>,
    /// The offset of the instruction running in the current frame, so an
    /// error can be mapped to a source location after it unwinds.
    pc: usize,
}

thread_local! {
    /// The top-level scope of the outermost program running without
    /// persistent globals on this thread, for nested VMs that run its
    /// callbacks.
    static PROGRAM_SCOPE: std::cell::RefCell<Option<Vec<Slot>>> =
        const { std::cell::RefCell::new(None) };
}

/// An active exception handler registered by [`Instruction::EnterTry`].
#[derive(Debug, Clone, Copy)]
struct Handler {
    /// Instruction offset, in the registering frame's chunk, that receives
    /// the thrown value.
    target: usize,
    /// Number of suspended callers when the handler was registered, which
    /// identifies the registering frame.
    frame_depth: usize,
    /// Operand stack height to restore before delivering the exception.
    stack_height: usize,
    /// Lexical scope depth of the registering frame to restore.
    scope_depth: usize,
    /// Number of active iterators of the registering frame to restore.
    iterator_depth: usize,
}

/// Execution state of one chunk: the program or a single call.
#[derive(Debug, Default)]
struct Frame {
    chunk: Arc<Chunk>,
    /// Instruction to resume at; only meaningful while the frame is suspended.
    resume: usize,
    scopes: Vec<Vec<Slot>>,
    captures: Vec<BytecodeCapture>,
    iterators: Vec<IteratorState>,
    /// Height of the operand stack when the frame started.
    stack_base: usize,
    /// The receiver, or `None` in a derived constructor before `super(...)`.
    this: Option<Value>,
    arguments: Vec<Value>,
    /// The function being run; `None` for the program.
    callee: Option<Function>,
    /// The constructor `new` was applied to, for constructor frames.
    new_target: Option<Function>,
    /// Normal script functions called as methods intentionally expose no
    /// receiver in the tree-walk compatibility semantics.
    method_without_receiver: bool,
    mode: ReturnMode,
    /// Execution counters of the function this frame runs, present only
    /// while a profiling engine is attached.
    profile: Option<Arc<crate::jit::FunctionCounters>>,
}

#[derive(Debug, Clone)]
enum IteratorState {
    Values { values: Vec<Value>, index: usize },
    Keys { keys: Vec<String>, index: usize },
    Object { iterator: Object },
}

/// What the caller does with the value a finished frame produces.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum ReturnMode {
    /// Push the returned value.
    #[default]
    Call,
    /// Apply the constructor return rules, then push the result.
    Construct,
    /// Like `Construct`, and also bind the result as the caller's `this`.
    SuperCall,
}

#[derive(Debug, Clone)]
struct Slot {
    value: Arc<Mutex<Option<Value>>>,
    kind: Option<crate::ast::VarKind>,
}

/// Which environment a binding instruction addresses.
#[derive(Debug, Clone, Copy)]
enum Target {
    /// The top-level scope of the program.
    Global,
    /// A scope of the running frame, counted outward from the innermost.
    Local(u16),
}

impl Vm {
    /// Creates a VM with an empty operand stack.
    pub fn new() -> Self {
        Self::default()
    }

    /// Constructs an instance by running a bytecode function with `new`.
    ///
    /// When called from native code running inside a realm evaluation, that
    /// realm's globals stay visible to the constructor; otherwise a
    /// constructor that reads globals may fail. This is intended for host
    /// APIs that need to invoke a constructor without an active script VM.
    pub fn construct_function(function: Function, arguments: &[Value]) -> JsResult<Value> {
        let argument_count = u16::try_from(arguments.len())
            .map_err(|_| JsError::runtime("too many constructor arguments"))?;
        let mut constants = Vec::with_capacity(arguments.len() + 1);
        constants.push(Value::Function(function));
        constants.extend_from_slice(arguments);
        let mut code = Vec::with_capacity(arguments.len() + 3);
        code.push(Instruction::Constant(0));
        for index in 0..arguments.len() {
            let index = u16::try_from(index + 1)
                .map_err(|_| JsError::runtime("too many constructor arguments"))?;
            code.push(Instruction::Constant(index));
        }
        code.push(Instruction::New(argument_count));
        code.push(Instruction::Return);
        let chunk = Chunk {
            locations: Vec::new(),
            code,
            constants,
            names: Vec::new(),
            functions: Vec::new(),
            source: None,
        };
        match crate::runtime::intrinsics::current_globals() {
            Some(globals) => Self::new().execute_with_globals_and_this(
                &chunk,
                ExecutionLimits::default(),
                globals,
                Value::Undefined,
            ),
            None => Self::new().execute(&chunk),
        }
    }

    /// Calls `function` with an explicit receiver and arguments.
    ///
    /// Bytecode functions execute in a fresh VM. When called from native code
    /// running inside a realm evaluation (such as a built-in's callback),
    /// that realm's globals stay visible; otherwise the callback can only
    /// depend on its receiver and arguments.
    pub fn call_function(
        function: Function,
        receiver: Value,
        arguments: &[Value],
    ) -> JsResult<Value> {
        Self::call_function_in(function, receiver, arguments, None)
    }

    /// Calls a bytecode function while retaining the supplied realm globals.
    pub(crate) fn call_function_with_globals(
        function: Function,
        receiver: Value,
        arguments: &[Value],
        globals: crate::runtime::GlobalState,
    ) -> JsResult<Value> {
        Self::call_function_in(function, receiver, arguments, Some(globals))
    }

    fn call_function_in(
        function: Function,
        receiver: Value,
        arguments: &[Value],
        globals: Option<crate::runtime::GlobalState>,
    ) -> JsResult<Value> {
        let argument_count = u16::try_from(arguments.len())
            .map_err(|_| JsError::runtime("too many function arguments"))?;
        let mut constants = Vec::with_capacity(arguments.len() + 2);
        constants.push(receiver);
        constants.push(Value::Function(function));
        constants.extend_from_slice(arguments);
        let mut code = Vec::with_capacity(arguments.len() + 4);
        code.push(Instruction::Constant(0));
        code.push(Instruction::Constant(1));
        for index in 0..arguments.len() {
            let index = u16::try_from(index + 2)
                .map_err(|_| JsError::runtime("too many function arguments"))?;
            code.push(Instruction::Constant(index));
        }
        code.push(Instruction::CallMethod(argument_count));
        code.push(Instruction::Return);
        let chunk = Chunk {
            locations: Vec::new(),
            code,
            constants,
            names: Vec::new(),
            functions: Vec::new(),
            source: None,
        };
        let mut vm = Self::new();
        match globals.or_else(crate::runtime::intrinsics::current_globals) {
            Some(globals) => vm.execute_with_globals_and_this(
                &chunk,
                ExecutionLimits::default(),
                globals,
                Value::Undefined,
            ),
            None => vm.execute(&chunk),
        }
    }

    /// Executes `chunk` and returns its completion value.
    pub fn execute(&mut self, chunk: &Chunk) -> JsResult<Value> {
        self.execute_with_limits(chunk, ExecutionLimits::default())
    }

    /// Executes `chunk` with caller-provided instruction and loop limits.
    ///
    /// One step is charged for every instruction. A loop iteration is charged
    /// when execution takes a backward jump, which keeps an infinite loop
    /// bounded even when its condition and body are otherwise inexpensive.
    /// Nested calls beyond `limits.call_depth_limit` fail with a limit error.
    pub fn execute_with_limits(
        &mut self,
        chunk: &Chunk,
        limits: ExecutionLimits,
    ) -> JsResult<Value> {
        self.execute_with_limits_and_globals(chunk, limits, None, Value::Undefined)
    }

    /// Executes `chunk` with persistent globals and a top-level receiver.
    pub(crate) fn execute_with_globals_and_this(
        &mut self,
        chunk: &Chunk,
        limits: ExecutionLimits,
        globals: crate::runtime::GlobalState,
        this_value: Value,
    ) -> JsResult<Value> {
        self.execute_with_limits_and_globals(chunk, limits, Some(globals), this_value)
    }

    fn execute_with_limits_and_globals(
        &mut self,
        chunk: &Chunk,
        limits: ExecutionLimits,
        globals: Option<crate::runtime::GlobalState>,
        this_value: Value,
    ) -> JsResult<Value> {
        log::debug!(
            "executing chunk ({} instructions, {} functions)",
            chunk.code.len(),
            chunk.functions.len()
        );
        self.stack.clear();
        self.callers.clear();
        self.handlers.clear();
        self.frame = Frame {
            chunk: Arc::new(chunk.clone()),
            this: Some(this_value),
            ..Frame::default()
        };
        self.steps_remaining = limits.step_limit;
        self.loop_iterations_remaining = limits.loop_iteration_limit;
        self.call_depth_limit = usize::try_from(limits.call_depth_limit).unwrap_or(usize::MAX);
        self.globals = globals;
        self.persistent_globals = self.globals.is_some();
        self.start_osr_session();
        if let Err(error) = self.prepare_persistent_globals(chunk) {
            self.globals = None;
            self.persistent_globals = false;
            self.finish_osr_session();
            return Err(error);
        }
        let globals = self.globals.clone();
        if globals.is_some() {
            return crate::runtime::intrinsics::with_globals(globals, || self.run_and_reset(0));
        }
        // Without persistent globals the program's top-level scope holds the
        // global bindings. Nested VMs that run its callbacks (for built-ins)
        // reach them through the thread's program scope.
        let previous = PROGRAM_SCOPE.with(|scope| scope.borrow().clone());
        let result = self.run_and_reset(0);
        PROGRAM_SCOPE.with(|scope| *scope.borrow_mut() = previous);
        result
    }

    /// Atomically declares every `DeclareGlobal` in `chunk` against the
    /// persistent global state before any instruction runs, matching the
    /// tree-walk "probe then apply" instantiation pass.
    fn prepare_persistent_globals(&self, chunk: &Chunk) -> JsResult<()> {
        let Some(globals) = &self.globals else {
            return Ok(());
        };
        let mut bindings = Vec::new();
        for instruction in &chunk.code {
            if let Instruction::DeclareGlobal { kind, name, .. } = instruction {
                let name = chunk
                    .names
                    .get(usize::from(*name))
                    .ok_or_else(|| JsError::runtime("bytecode binding name is missing"))?;
                bindings.push((name.clone(), *kind));
            }
        }
        globals.instantiate_bytecode_bindings(&bindings)
    }

    /// Runs from `start` in the running frame, logs the outcome, and clears
    /// all execution state so no script value outlives the run.
    fn run_and_reset(&mut self, start: usize) -> JsResult<Value> {
        let result = self.run(start);
        match &result {
            Ok(_) => log::debug!("chunk finished with {} steps left", self.steps_remaining),
            Err(error) => log::debug!("chunk failed ({:?}): {}", error.category, error.message),
        }
        // Drop references to script values held by an abandoned run.
        self.stack.clear();
        self.callers.clear();
        self.handlers.clear();
        self.frame = Frame::default();
        self.globals = None;
        self.persistent_globals = false;
        self.finish_osr_session();
        result
    }

    /// Runs until the program returns or an error nothing handles.
    ///
    /// Exceptions are resolved here, entirely inside the VM: an error raised
    /// by an instruction, a callee, or a host function is delivered to the
    /// innermost active handler, and execution resumes at its target.
    fn run(&mut self, mut start: usize) -> JsResult<Value> {
        loop {
            match self.run_from(start) {
                Ok(value) => return Ok(value),
                Err(mut error) => {
                    self.locate(&mut error);
                    start = self.unwind(error)?;
                }
            }
        }
    }

    /// Attaches the running instruction's source location (and its script
    /// name) to an error that does not have one yet. The lookup only runs
    /// on this error path.
    fn locate(&self, error: &mut JsError) {
        if error.location.is_some() {
            return;
        }
        let chunk = &self.frame.chunk;
        if let Some(location) = chunk.error_location(self.pc) {
            error.location = Some(location);
            error.script = chunk.source.as_ref().and_then(|source| source.name.clone());
        }
    }

    /// Delivers `error` to the innermost handler and returns the offset to
    /// resume at in the (possibly different) running frame.
    ///
    /// Callee frames above the handler's frame are discarded without
    /// finishing, and the operand stack and scope depth return to what the
    /// handler recorded. Errors that scripts cannot catch, or any error with
    /// no handler, are returned unchanged as the script's failure.
    fn unwind(&mut self, error: JsError) -> JsResult<usize> {
        if !error.category.is_catchable() {
            return Err(error);
        }
        let Some(handler) = self.handlers.pop() else {
            return Err(error);
        };
        log::debug!(
            "unwinding {} frame(s) to a handler: {}",
            self.callers.len().saturating_sub(handler.frame_depth),
            error.message
        );
        while self.callers.len() > handler.frame_depth {
            self.frame = self
                .callers
                .pop()
                .ok_or_else(|| JsError::runtime("bytecode call stack underflow"))?;
        }
        self.stack.truncate(handler.stack_height);
        self.frame.scopes.truncate(handler.scope_depth);
        self.frame.iterators.truncate(handler.iterator_depth);
        self.push(error.into_caught_value());
        Ok(handler.target)
    }

    fn run_from(&mut self, start: usize) -> JsResult<Value> {
        let mut chunk = Arc::clone(&self.frame.chunk);
        let mut instruction_pointer = start;
        while let Some(instruction) = chunk.code.get(instruction_pointer).copied() {
            if self.steps_remaining == 0 {
                log::warn!("instruction step limit reached in the bytecode VM");
                return Err(JsError::with_context(
                    crate::JsErrorCategory::Limit,
                    "Script exceeded the evaluation step limit",
                    "bytecode instruction budget",
                ));
            }
            self.steps_remaining -= 1;
            self.pc = instruction_pointer;
            instruction_pointer += 1;
            // Set when the instruction pushed or popped a frame.
            let mut switched = false;
            match instruction {
                Instruction::NewRegExp { pattern, flags } => {
                    let pattern = property_name(&chunk, pattern)?;
                    let flags = property_name(&chunk, flags)?;
                    self.push(Value::Object(crate::runtime::regexp::create(
                        &pattern, &flags,
                    )?));
                }

                Instruction::Constant(index) => self.push(
                    chunk
                        .constants
                        .get(usize::from(index))
                        .cloned()
                        .ok_or_else(|| {
                            bytecode_error(
                                &chunk,
                                instruction_pointer - 1,
                                "bytecode constant index is invalid",
                            )
                        })?,
                ),
                Instruction::Pop => {
                    self.pop()?;
                }
                Instruction::Lift(depth) => {
                    let index = self
                        .stack
                        .len()
                        .checked_sub(1 + usize::from(depth))
                        .ok_or_else(stack_underflow)?;
                    let value = self.stack.remove(index);
                    self.push(value);
                }
                Instruction::IteratorStep => {
                    let value = self.iterator_step()?.unwrap_or(Value::Undefined);
                    self.push(value);
                }
                Instruction::IteratorRest => {
                    let mut values = Vec::new();
                    while let Some(value) = self.iterator_step()? {
                        values.push(value);
                    }
                    self.push(Value::Array(new_array(values)));
                }
                Instruction::ObjectRest(count) => {
                    let keys = self.pop_arguments(count)?;
                    let source = self.pop()?;
                    if is_nullish(&source) {
                        return Err(JsError::new(format!(
                            "Cannot destructure `{source}` as it is {source}"
                        )));
                    }
                    let rest = Object::new();
                    copy_data_properties(&rest, &source)?;
                    for key in &keys {
                        rest.remove(&to_property_key(key));
                    }
                    self.push(Value::Object(rest));
                }
                Instruction::RenewScope => {
                    let scope = self
                        .frame
                        .scopes
                        .last_mut()
                        .ok_or_else(|| JsError::runtime("bytecode scope underflow"))?;
                    for slot in scope.iter_mut() {
                        let value = slot.value.lock().unwrap().clone();
                        slot.value = Arc::new(Mutex::new(value));
                    }
                }
                Instruction::LoadArgumentsFrom(start) => {
                    let values = self
                        .frame
                        .arguments
                        .get(usize::from(start)..)
                        .map(<[Value]>::to_vec)
                        .unwrap_or_default();
                    self.push(Value::Array(new_array(values)));
                }
                Instruction::LoadNewTarget => {
                    let target = self
                        .frame
                        .new_target
                        .clone()
                        .map_or(Value::Undefined, Value::Function);
                    self.push(target);
                }
                Instruction::Await | Instruction::Yield => {
                    let value = self.pop()?;
                    if !self.callers.is_empty() {
                        return Err(JsError::runtime(
                            "bytecode suspended outside its coroutine frame",
                        ));
                    }
                    let kind = if instruction == Instruction::Await {
                        coroutine::Suspend::Await
                    } else {
                        coroutine::Suspend::Yield
                    };
                    self.suspended = Some((kind, instruction_pointer));
                    return Ok(value);
                }
                Instruction::GetIterator => {
                    let value = self.pop()?;
                    let iterator = get_iterator(&value)?;
                    self.push(iterator);
                }
                Instruction::DelegateNext(target) => {
                    let received = self.pop()?;
                    let iterator = self.peek()?.clone();
                    let next = load_property(&iterator, "next")?;
                    let Value::Function(next) = next else {
                        return Err(JsError::new("iterator has no next method"));
                    };
                    let result =
                        crate::runtime::intrinsics::call_function(&next, iterator, &[received])?;
                    let done = is_truthy(&load_property(&result, "done")?);
                    let value = load_property(&result, "value")?;
                    if done {
                        self.pop()?;
                        self.push(value);
                        validate_jump(target, &chunk, instruction_pointer - 1)?;
                        instruction_pointer = target;
                    } else {
                        self.push(value);
                    }
                }
                Instruction::Swap => {
                    let right = self.pop()?;
                    let left = self.pop()?;
                    self.push(right);
                    self.push(left);
                }
                Instruction::Dup => {
                    let value = self.peek()?.clone();
                    self.push(value);
                }
                Instruction::Jump(target) => {
                    validate_jump(target, &chunk, instruction_pointer - 1)?;
                    if target < instruction_pointer {
                        self.next_loop_iteration()?;
                        if self.osr.is_some() && self.callers.is_empty() {
                            match self.loop_back_edge(target)? {
                                osr::OsrStep::Stay => {}
                                osr::OsrStep::Finished(value) => return Ok(value),
                                osr::OsrStep::Resume => switched = true,
                            }
                        }
                    }
                    instruction_pointer = target;
                }
                Instruction::Throw => {
                    let value = self.pop()?;
                    return Err(JsError::rethrown(value));
                }
                Instruction::EnterTry(target) => {
                    validate_jump(target, &chunk, instruction_pointer - 1)?;
                    self.handlers.push(Handler {
                        target,
                        frame_depth: self.callers.len(),
                        stack_height: self.stack.len(),
                        scope_depth: self.frame.scopes.len(),
                        iterator_depth: self.frame.iterators.len(),
                    });
                }
                Instruction::ExitTry => match self.handlers.pop() {
                    Some(handler) if handler.frame_depth == self.callers.len() => {}
                    _ => {
                        return Err(bytecode_error(
                            &chunk,
                            instruction_pointer - 1,
                            "bytecode exited an exception handler it does not own",
                        ));
                    }
                },
                Instruction::Return => {
                    if self.callers.is_empty() {
                        return Ok(self.stack.pop().unwrap_or(Value::Undefined));
                    }
                    self.finish_frame()?;
                    switched = true;
                }
                Instruction::Unary(operator) => {
                    let value = self.pop()?;
                    self.push(unary(operator, &value));
                }
                Instruction::Binary(operator) => {
                    let right = self.pop()?;
                    let left = self.pop()?;
                    self.push(binary(operator, &left, &right)?);
                }
                Instruction::Dup2 => {
                    let length = self.stack.len();
                    if length < 2 {
                        return Err(stack_underflow());
                    }
                    let (first, second) = (
                        self.stack[length - 2].clone(),
                        self.stack[length - 1].clone(),
                    );
                    self.push(first);
                    self.push(second);
                }
                Instruction::MoveTop(passed) => {
                    let value = self.pop()?;
                    let at = self
                        .stack
                        .len()
                        .checked_sub(usize::from(passed))
                        .ok_or_else(stack_underflow)?;
                    self.stack.insert(at, value);
                }
                Instruction::JumpIfNullish(target) => {
                    validate_jump(target, &chunk, instruction_pointer - 1)?;
                    if is_nullish(self.stack.last().ok_or_else(stack_underflow)?) {
                        instruction_pointer = target;
                    }
                }
                Instruction::DeleteProperty(index) => {
                    let key = property_name(&chunk, index)?;
                    let target = self.pop()?;
                    self.push(Value::Boolean(delete_property(&target, &key)?));
                }
                Instruction::DeleteComputedProperty => {
                    let key = to_property_key(&self.pop()?);
                    let target = self.pop()?;
                    self.push(Value::Boolean(delete_property(&target, &key)?));
                }
                Instruction::ArrayPush => {
                    let value = self.pop()?;
                    append_to_array(self.peek()?, value)?;
                }
                Instruction::ArrayExtend => {
                    let source = self.pop()?;
                    let values = spread_values(&source)?;
                    let array = self.peek()?.clone();
                    for value in values {
                        append_to_array(&array, value)?;
                    }
                }
                Instruction::IteratorStart(kind) => {
                    let value = self.pop()?;
                    let iterator = match kind {
                        IterationKind::Of => match value {
                            Value::Array(array) => IteratorState::Values {
                                values: (0..array_len(&array))
                                    .map(|i| get_array_property(&array, &i.to_string()))
                                    .collect(),
                                index: 0,
                            },
                            Value::String(text) => IteratorState::Values {
                                values: text
                                    .chars()
                                    .map(|c| Value::String(c.to_string()))
                                    .collect(),
                                index: 0,
                            },
                            Value::Object(object) => {
                                let Some(Value::Function(iterator)) =
                                    object.get_property("@@iterator")?
                                else {
                                    return Err(JsError::runtime("object is not iterable"));
                                };
                                let iterator =
                                    iterator.call_with_this(Value::Object(object), &[])?;
                                let Value::Object(iterator) = iterator else {
                                    return Err(JsError::runtime(
                                        "iterator method did not return an object",
                                    ));
                                };
                                IteratorState::Object { iterator }
                            }
                            other => {
                                return Err(JsError::runtime(format!("`{other}` is not iterable")));
                            }
                        },
                        IterationKind::In => match value {
                            value @ (Value::Object(_) | Value::Array(_)) => {
                                let is_array = matches!(value, Value::Array(_));
                                let object = match value {
                                    Value::Object(object) | Value::Array(object) => object,
                                    _ => unreachable!(),
                                };
                                IteratorState::Keys {
                                    keys: object
                                        .enumerable_keys()
                                        .into_iter()
                                        .filter(|key| {
                                            !(key.starts_with("@@")
                                                || key.starts_with("[[")
                                                || (is_array && key == "length"))
                                        })
                                        .collect(),
                                    index: 0,
                                }
                            }
                            other => {
                                return Err(JsError::runtime(format!(
                                    "Cannot enumerate `{other}`"
                                )));
                            }
                        },
                    };
                    self.frame.iterators.push(iterator);
                }
                Instruction::IteratorNext(target) => {
                    let next = match self.frame.iterators.last_mut() {
                        Some(IteratorState::Values { values, index }) if *index < values.len() => {
                            let value = values[*index].clone();
                            *index += 1;
                            Some(value)
                        }
                        Some(IteratorState::Keys { keys, index }) if *index < keys.len() => {
                            let value = Value::String(keys[*index].clone());
                            *index += 1;
                            Some(value)
                        }
                        Some(IteratorState::Object { iterator }) => {
                            let Some(Value::Function(next)) = iterator.get_property("next")? else {
                                return Err(JsError::runtime("iterator has no next method"));
                            };
                            let result =
                                next.call_with_this(Value::Object(iterator.clone()), &[])?;
                            let Value::Object(result) = result else {
                                return Err(JsError::runtime(
                                    "iterator next() did not return an object",
                                ));
                            };
                            if matches!(result.get("done"), Some(Value::Boolean(true))) {
                                self.frame.iterators.pop();
                                None
                            } else {
                                Some(result.get("value").unwrap_or(Value::Undefined))
                            }
                        }
                        Some(_) => {
                            self.frame.iterators.pop();
                            None
                        }
                        None => return Err(JsError::runtime("bytecode iterator stack underflow")),
                    };
                    if let Some(value) = next {
                        self.push(value);
                    } else {
                        validate_jump(target, &chunk, instruction_pointer - 1)?;
                        instruction_pointer = target;
                    }
                }
                Instruction::IteratorEnd => {
                    self.frame
                        .iterators
                        .pop()
                        .ok_or_else(|| JsError::runtime("bytecode iterator stack underflow"))?;
                }
                Instruction::SpreadProperties => {
                    let source = self.pop()?;
                    let Value::Object(target) = self.peek()? else {
                        return Err(JsError::runtime(
                            "bytecode object spread target is not an object",
                        ));
                    };
                    copy_data_properties(target, &source)?;
                }
                Instruction::CallSpread => {
                    let arguments = self.pop_spread_arguments()?;
                    let callee = self.pop()?;
                    switched =
                        self.call(callee, Value::Undefined, arguments, instruction_pointer)?;
                }
                Instruction::CallMethodSpread => {
                    let arguments = self.pop_spread_arguments()?;
                    let callee = self.pop()?;
                    let receiver = self.pop()?;
                    switched = self.call(callee, receiver, arguments, instruction_pointer)?;
                }
                Instruction::NewSpread => {
                    let arguments = self.pop_spread_arguments()?;
                    let constructor = self.pop()?;
                    let Value::Function(function) = constructor else {
                        return Err(not_a_constructor(&constructor));
                    };
                    switched = self.construct(
                        function.clone(),
                        function,
                        arguments,
                        ReturnMode::Construct,
                        instruction_pointer,
                    )?;
                }
                Instruction::JumpIfFalse(target) => {
                    validate_jump(target, &chunk, instruction_pointer - 1)?;
                    if !is_truthy(self.stack.last().ok_or_else(stack_underflow)?) {
                        instruction_pointer = target;
                    }
                }
                Instruction::JumpIfTrue(target) => {
                    validate_jump(target, &chunk, instruction_pointer - 1)?;
                    if is_truthy(self.stack.last().ok_or_else(stack_underflow)?) {
                        instruction_pointer = target;
                    }
                }
                Instruction::LoadProperty(index) => {
                    let key = property_name(&chunk, index)?;
                    let target = self.pop()?;
                    let getter = match &target {
                        Value::Object(object) => object.script_getter(&key),
                        Value::Function(function) => function.script_getter(&key),
                        _ => None,
                    };
                    if let Some(getter) = getter {
                        switched = self.call(
                            Value::Function(getter),
                            target,
                            Vec::new(),
                            instruction_pointer,
                        )?;
                    } else {
                        self.push(load_property(&target, &key)?);
                    }
                }
                Instruction::LoadComputedProperty => {
                    let key = to_property_key(&self.pop()?);
                    let target = self.pop()?;
                    let getter = match &target {
                        Value::Object(object) => object.script_getter(&key),
                        Value::Function(function) => function.script_getter(&key),
                        _ => None,
                    };
                    if let Some(getter) = getter {
                        switched = self.call(
                            Value::Function(getter),
                            target,
                            Vec::new(),
                            instruction_pointer,
                        )?;
                    } else {
                        self.push(load_property(&target, &key)?);
                    }
                }
                Instruction::StoreProperty(index) => {
                    let key = property_name(&chunk, index)?;
                    let value = self.pop()?;
                    let target = self.pop()?;
                    let setter = match &target {
                        Value::Object(object) => object.script_setter(&key),
                        Value::Function(function) => function.script_setter(&key),
                        _ => None,
                    };
                    if let Some(setter) = setter {
                        switched = self.call(
                            Value::Function(setter),
                            target,
                            vec![value],
                            instruction_pointer,
                        )?;
                    } else {
                        store_property(&target, key, &value)?;
                        self.push(value);
                    }
                }
                Instruction::StoreComputedProperty => {
                    let value = self.pop()?;
                    let key = to_property_key(&self.pop()?);
                    let target = self.pop()?;
                    let setter = match &target {
                        Value::Object(object) => object.script_setter(&key),
                        Value::Function(function) => function.script_setter(&key),
                        _ => None,
                    };
                    if let Some(setter) = setter {
                        switched = self.call(
                            Value::Function(setter),
                            target,
                            vec![value],
                            instruction_pointer,
                        )?;
                    } else {
                        store_property(&target, key, &value)?;
                        self.push(value);
                    }
                }
                Instruction::LoadThis => {
                    if let Some(this) = self.frame.this.clone() {
                        self.push(this);
                    } else if self.frame.method_without_receiver {
                        return Err(JsError::new("`this` is not defined"));
                    } else if self
                        .frame
                        .callee
                        .as_ref()
                        .and_then(Function::template)
                        .is_some_and(|template| template.kind == CallableKind::DerivedConstructor)
                    {
                        return Err(JsError::new(
                            "Must call super constructor in derived class before accessing `this`",
                        ));
                    } else {
                        self.push(Value::Undefined);
                    }
                }
                Instruction::LoadArgument(index) => {
                    let argument = self
                        .frame
                        .arguments
                        .get(usize::from(index))
                        .cloned()
                        .unwrap_or(Value::Undefined);
                    self.push(argument);
                }
                Instruction::LoadArguments => {
                    let arguments = &self.frame.arguments;
                    let array = Object::new();
                    for (index, value) in arguments.iter().cloned().enumerate() {
                        array.set(index.to_string(), value);
                    }
                    array.set("length", Value::Number(arguments.len() as f64));
                    self.push(Value::Array(array));
                }
                Instruction::LoadCapture { index, name } => {
                    let capture = self
                        .frame
                        .captures
                        .get(usize::from(index))
                        .ok_or_else(|| JsError::runtime("bytecode capture is invalid"))?;
                    let value = capture.value.lock().unwrap().clone();
                    let Some(value) = value else {
                        let name = self.binding_name(name, &chunk)?;
                        return Err(JsError::new(format!(
                            "Cannot access `{name}` before initialization"
                        )));
                    };
                    self.push(value);
                }
                Instruction::StoreCapture { index, name } => {
                    let name = self.binding_name(name, &chunk)?.to_owned();
                    let value = self.peek()?.clone();
                    let capture = self
                        .frame
                        .captures
                        .get(usize::from(index))
                        .ok_or_else(|| JsError::runtime("bytecode capture is invalid"))?;
                    if capture.value.lock().unwrap().is_none() {
                        return Err(JsError::new(format!(
                            "Cannot access `{name}` before initialization"
                        )));
                    }
                    if capture.kind == Some(crate::ast::VarKind::Const) {
                        return Err(JsError::new(format!("Assignment to constant `{name}`")));
                    }
                    *capture.value.lock().unwrap() = Some(value);
                }
                Instruction::MakeFunction(index) => {
                    let template = function_template(&chunk, index)?;
                    let captures = self.make_captures(&template)?;
                    let is_arrow = template.kind == CallableKind::Arrow;
                    let lexical_this =
                        is_arrow.then(|| self.frame.this.clone().unwrap_or(Value::Undefined));
                    // Arrows read `super` through their enclosing method.
                    let home_object = if is_arrow {
                        self.frame.callee.as_ref().and_then(Function::home_object)
                    } else {
                        None
                    };
                    let function = Function::from_template_with_captures(
                        template,
                        home_object,
                        None,
                        None,
                        captures,
                        lexical_this,
                    );
                    self.push(Value::Function(function));
                }
                Instruction::Call(count) => {
                    let arguments = self.pop_arguments(count)?;
                    let callee = self.pop()?;
                    switched =
                        self.call(callee, Value::Undefined, arguments, instruction_pointer)?;
                }
                Instruction::CallMethod(count) => {
                    let arguments = self.pop_arguments(count)?;
                    let callee = self.pop()?;
                    let receiver = self.pop()?;
                    switched = self.call(callee, receiver, arguments, instruction_pointer)?;
                }
                Instruction::CallMethodNamed { count, name } => {
                    let arguments = self.pop_arguments(count)?;
                    let callee = self.pop()?;
                    let receiver = self.pop()?;
                    if !matches!(callee, Value::Function(_)) {
                        let name = property_name(&chunk, name)?;
                        return Err(not_a_method(&name));
                    }
                    switched = self.call(callee, receiver, arguments, instruction_pointer)?;
                }
                Instruction::New(count) => {
                    let arguments = self.pop_arguments(count)?;
                    let constructor = self.pop()?;
                    let Value::Function(function) = constructor else {
                        return Err(not_a_constructor(&constructor));
                    };
                    if function.template().is_none() {
                        self.push(function.construct(&arguments)?);
                        continue;
                    }
                    switched = self.construct(
                        function.clone(),
                        function,
                        arguments,
                        ReturnMode::Construct,
                        instruction_pointer,
                    )?;
                }
                Instruction::SuperCall(count) => {
                    let arguments = self.pop_arguments(count)?;
                    switched = self.super_call(arguments, instruction_pointer)?;
                }
                Instruction::SuperCallSpread => {
                    let arguments = self.pop_spread_arguments()?;
                    switched = self.super_call(arguments, instruction_pointer)?;
                }
                Instruction::LoadSuperProperty(index) => {
                    let key = property_name(&chunk, index)?;
                    let prototype = self
                        .frame
                        .callee
                        .as_ref()
                        .and_then(Function::home_object)
                        .ok_or_else(|| JsError::runtime("`super` has no home object"))?
                        .prototype();
                    let receiver = self.frame.this.clone().unwrap_or(Value::Undefined);
                    let value = match prototype {
                        Some(prototype) => prototype
                            .get_property_with_receiver(&key, &receiver)?
                            .unwrap_or(Value::Undefined),
                        None => Value::Undefined,
                    };
                    self.push(value);
                }
                Instruction::LoadSuperComputedProperty => {
                    let key = to_property_key(&self.pop()?);
                    let prototype = self
                        .frame
                        .callee
                        .as_ref()
                        .and_then(Function::home_object)
                        .ok_or_else(|| JsError::runtime("`super` has no home object"))?
                        .prototype();
                    let receiver = self.frame.this.clone().unwrap_or(Value::Undefined);
                    let value = match prototype {
                        Some(prototype) => prototype
                            .get_property_with_receiver(&key, &receiver)?
                            .unwrap_or(Value::Undefined),
                        None => Value::Undefined,
                    };
                    self.push(value);
                }
                Instruction::DefineClass {
                    function,
                    has_superclass,
                } => {
                    let parent = if has_superclass {
                        Some(self.pop_superclass()?)
                    } else {
                        None
                    };
                    let template = function_template(&chunk, function)?;
                    let parent_prototype = parent.as_ref().and_then(prototype_of);
                    let prototype = Object::with_prototype(parent_prototype);
                    let captures = self.make_captures(&template)?;
                    let class = Function::from_template_with_captures(
                        template,
                        Some(prototype.clone()),
                        parent,
                        Some(prototype),
                        captures,
                        None,
                    );
                    self.push(Value::Function(class));
                }
                Instruction::DefineMethod { function, name } => {
                    let key = property_name(&chunk, name)?;
                    let template = function_template(&chunk, function)?;
                    let captures = self.make_captures(&template)?;
                    let Some(Value::Function(class)) = self.stack.last() else {
                        return Err(JsError::runtime("method defined without a class"));
                    };
                    let target = prototype_of(class)
                        .ok_or_else(|| JsError::runtime("class has no prototype"))?;
                    let method = Function::from_template_with_captures(
                        template.clone(),
                        Some(target.clone()),
                        None,
                        None,
                        captures.clone(),
                        None,
                    );
                    target.set(key.clone(), Value::Function(method));
                    target.set_enumerable(&key, false);
                }
                Instruction::DefineStaticMethod { function, name } => {
                    let key = property_name(&chunk, name)?;
                    let template = function_template(&chunk, function)?;
                    let captures = self.make_captures(&template)?;
                    let Some(Value::Function(class)) = self.stack.last() else {
                        return Err(JsError::runtime("static method defined without a class"));
                    };
                    let method = Function::from_template_with_captures(
                        template.clone(),
                        None,
                        None,
                        None,
                        captures.clone(),
                        None,
                    );
                    class.set_own(&key, Value::Function(method));
                }
                Instruction::DefineStaticField(name) => {
                    let key = property_name(&chunk, name)?;
                    let value = self.pop()?;
                    let Some(Value::Function(class)) = self.stack.last() else {
                        return Err(JsError::runtime("static field defined without a class"));
                    };
                    class.set_own(&key, value);
                }
                Instruction::DefineComputedStaticField => {
                    let value = self.pop()?;
                    let key = to_property_key(&self.pop()?);
                    let Some(Value::Function(class)) = self.stack.last() else {
                        return Err(JsError::runtime("static field defined without a class"));
                    };
                    class.set_own(&key, value);
                }
                Instruction::DefineComputedMethod {
                    function,
                    is_static,
                } => {
                    let key = to_property_key(&self.pop()?);
                    let template = function_template(&chunk, function)?;
                    let captures = self.make_captures(&template)?;
                    let Some(Value::Function(class)) = self.stack.last() else {
                        return Err(JsError::runtime("method defined without a class"));
                    };
                    if is_static {
                        let method = Function::from_template_with_captures(
                            template.clone(),
                            None,
                            None,
                            None,
                            captures.clone(),
                            None,
                        );
                        class.set_own(&key, Value::Function(method));
                    } else {
                        let prototype = prototype_of(class)
                            .ok_or_else(|| JsError::runtime("class has no prototype"))?;
                        let method = Function::from_template_with_captures(
                            template.clone(),
                            Some(prototype.clone()),
                            None,
                            None,
                            captures.clone(),
                            None,
                        );
                        prototype.set(key.clone(), Value::Function(method));
                        prototype.set_enumerable(&key, false);
                    }
                }
                Instruction::DefineAccessor {
                    function,
                    name,
                    is_setter,
                    is_static,
                } => {
                    let key = if name == u16::MAX {
                        to_property_key(&self.pop()?)
                    } else {
                        property_name(&chunk, name)?
                    };
                    let template = function_template(&chunk, function)?;
                    let captures = self.make_captures(&template)?;
                    let Some(Value::Function(class)) = self.stack.last() else {
                        return Err(JsError::runtime("accessor defined without a class"));
                    };
                    let target = if is_static { None } else { prototype_of(class) };
                    let accessor = Function::from_template_with_captures(
                        template.clone(),
                        target.clone(),
                        None,
                        None,
                        captures.clone(),
                        None,
                    );
                    if is_setter {
                        if is_static {
                            class.define_script_accessor(key, None, Some(accessor));
                        } else {
                            target
                                .unwrap()
                                .define_script_accessor(key, None, Some(accessor));
                        }
                    } else {
                        if is_static {
                            class.define_script_accessor(key, Some(accessor), None);
                        } else {
                            target
                                .unwrap()
                                .define_script_accessor(key, Some(accessor), None);
                        }
                    }
                }
                Instruction::DefineObjectAccessor { name, is_setter } => {
                    let Value::Function(accessor) = self.pop()? else {
                        return Err(JsError::runtime("object accessor is not a function"));
                    };
                    let key = if name == u16::MAX {
                        to_property_key(&self.pop()?)
                    } else {
                        property_name(&chunk, name)?
                    };
                    let Some(Value::Object(object)) = self.stack.last() else {
                        return Err(JsError::runtime(
                            "object accessor defined without an object literal",
                        ));
                    };
                    // A data property of the same key written earlier in the
                    // literal is replaced by the accessor.
                    object.remove(&key);
                    if is_setter {
                        object.define_script_accessor(key, None, Some(accessor));
                    } else {
                        object.define_script_accessor(key, Some(accessor), None);
                    }
                }
                Instruction::NewObject => self.push(Value::Object(Object::new())),
                Instruction::NewArray(count) => {
                    let values = self.pop_arguments(count)?;
                    let array = Object::new();
                    for (index, value) in values.into_iter().enumerate() {
                        array.set(index.to_string(), value);
                    }
                    array.set("length", Value::Number(f64::from(count)));
                    self.push(Value::Array(array));
                }
                Instruction::DefineProperty(index) => {
                    let key = property_name(&chunk, index)?;
                    let value = self.pop()?;
                    store_property(self.peek()?, key, &value)?;
                }
                Instruction::DefineComputedProperty => {
                    let value = self.pop()?;
                    let key = to_property_key(&self.pop()?);
                    store_property(self.peek()?, key, &value)?;
                }
                Instruction::EnterScope(slot_count) => {
                    self.frame.scopes.push(
                        (0..usize::from(slot_count))
                            .map(|_| Slot {
                                value: Arc::new(Mutex::new(None)),
                                kind: None,
                            })
                            .collect(),
                    );
                    if self.globals.is_none()
                        && self.callers.is_empty()
                        && self.frame.callee.is_none()
                        && self.frame.scopes.len() == 1
                        && slot_count > 0
                    {
                        let scope = self.frame.scopes[0].clone();
                        PROGRAM_SCOPE.with(|program| *program.borrow_mut() = Some(scope));
                    }
                }
                Instruction::ExitScope => {
                    self.frame
                        .scopes
                        .pop()
                        .ok_or_else(|| JsError::runtime("bytecode scope underflow"))?;
                }
                Instruction::DeclareGlobal { slot, kind, name } => {
                    if self.globals.is_some() {
                        // Persistent globals were declared atomically in
                        // `prepare_persistent_globals` before the run started.
                    } else {
                        self.declare(Target::Global, slot, kind, name, &chunk)?;
                    }
                }
                Instruction::DeclareLocal { slot, kind, name } => {
                    self.declare(Target::Local(0), slot, kind, name, &chunk)?;
                }
                Instruction::LoadGlobal { slot, name } => {
                    let value = if let Some(globals) = &self.globals {
                        let name = self.binding_name(name, &chunk)?;
                        globals.bytecode_load(name)?
                    } else {
                        self.load(Target::Global, slot, name, &chunk)?
                    };
                    self.push(value);
                }
                Instruction::LoadLocal { depth, slot, name } => {
                    let value = self.load(Target::Local(depth), slot, name, &chunk)?;
                    self.push(value);
                }
                Instruction::InitializeGlobal { slot, name } => {
                    let value = self.pop()?;
                    if let Some(globals) = &self.globals {
                        let name = self.binding_name(name, &chunk)?;
                        globals.bytecode_initialize(name, value)?;
                    } else {
                        self.initialize(Target::Global, slot, value, name, &chunk)?;
                    }
                }
                Instruction::InitializeLocal { depth, slot, name } => {
                    let value = self.pop()?;
                    self.initialize(Target::Local(depth), slot, value, name, &chunk)?;
                }
                Instruction::StoreGlobal { slot, name } => {
                    let value = self.peek()?.clone();
                    if let Some(globals) = &self.globals {
                        let name = self.binding_name(name, &chunk)?;
                        globals.bytecode_store(name, value)?;
                    } else {
                        self.store(Target::Global, slot, value, name, &chunk)?;
                    }
                }
                Instruction::StoreLocal { depth, slot, name } => {
                    let value = self.peek()?.clone();
                    self.store(Target::Local(depth), slot, value, name, &chunk)?;
                }
                Instruction::LoadUnresolved { name } => {
                    let name = self.binding_name(name, &chunk)?;
                    if let Some(globals) = &self.globals
                        && globals.bytecode_has(name)
                    {
                        self.push(globals.bytecode_load(name)?);
                        continue;
                    }
                    if let Some(value) = builtins::value(name) {
                        self.push(value);
                        continue;
                    }
                    return Err(JsError::new(format!("`{name}` is not defined")));
                }
                Instruction::TypeofUnresolved { name } => {
                    let name = self.binding_name(name, &chunk)?;
                    if let Some(globals) = &self.globals
                        && globals.bytecode_has(name)
                    {
                        let value = globals.bytecode_load(name)?;
                        self.push(unary(UnaryOperator::Typeof, &value));
                        continue;
                    }
                    if let Some(value) = builtins::value(name) {
                        self.push(unary(UnaryOperator::Typeof, &value));
                        continue;
                    }
                    self.push(Value::String("undefined".to_owned()));
                }
                Instruction::StoreUnresolved { name } => {
                    let name = self.binding_name(name, &chunk)?;
                    if let Some(globals) = &self.globals {
                        let value = self.peek()?.clone();
                        globals.bytecode_store(name, value)?;
                        continue;
                    }
                    return Err(JsError::new(format!("`{name}` is not defined")));
                }
            }
            if switched {
                // The callee's first instruction, or the caller's next one.
                chunk = Arc::clone(&self.frame.chunk);
                instruction_pointer = self.frame.resume;
            }
        }
        log::error!("bytecode ended without a return instruction");
        Err(JsError::runtime(
            "bytecode ended without a return instruction",
        ))
    }

    fn push(&mut self, value: Value) {
        self.stack.push(value);
    }

    /// The captured bindings a closure made from `template` gets when it is
    /// created in the running frame.
    fn make_captures(&self, template: &FunctionTemplate) -> JsResult<Vec<BytecodeCapture>> {
        let mut captures = Vec::with_capacity(template.captures.len());
        for source in &template.captures {
            let capture = match source {
                crate::bytecode::CaptureSource::Local { depth, slot } => {
                    let scope = scope_index(self.frame.scopes.len(), Target::Local(*depth))?;
                    let slot = self.frame.scopes[scope]
                        .get(usize::from(*slot))
                        .ok_or_else(|| JsError::runtime("bytecode capture slot is invalid"))?;
                    BytecodeCapture {
                        value: Arc::clone(&slot.value),
                        kind: slot.kind,
                    }
                }
                crate::bytecode::CaptureSource::Capture { index } => self
                    .frame
                    .captures
                    .get(usize::from(*index))
                    .cloned()
                    .ok_or_else(|| JsError::runtime("bytecode capture is invalid"))?,
            };
            captures.push(capture);
        }
        Ok(captures)
    }

    /// The next value of the innermost active iterator, or `None` once it is
    /// exhausted. An exhausted iterator stays active until `IteratorEnd`.
    fn iterator_step(&mut self) -> JsResult<Option<Value>> {
        let iterator = match self.frame.iterators.last_mut() {
            Some(IteratorState::Values { values, index }) => {
                let value = values.get(*index).cloned();
                *index += usize::from(value.is_some());
                return Ok(value);
            }
            Some(IteratorState::Keys { keys, index }) => {
                let value = keys.get(*index).cloned().map(Value::String);
                *index += usize::from(value.is_some());
                return Ok(value);
            }
            Some(IteratorState::Object { iterator }) => iterator.clone(),
            None => return Err(JsError::runtime("bytecode iterator stack underflow")),
        };
        let Some(Value::Function(next)) = iterator.get_property("next")? else {
            return Err(JsError::runtime("iterator has no next method"));
        };
        let result = next.call_with_this(Value::Object(iterator), &[])?;
        let Value::Object(result) = result else {
            return Err(JsError::runtime("iterator next() did not return an object"));
        };
        if is_truthy(&result.get_property("done")?.unwrap_or(Value::Undefined)) {
            if let Some(state) = self.frame.iterators.last_mut() {
                *state = IteratorState::Values {
                    values: Vec::new(),
                    index: 0,
                };
            }
            return Ok(None);
        }
        Ok(Some(
            result.get_property("value")?.unwrap_or(Value::Undefined),
        ))
    }

    /// Runs `super(arguments)` in the running derived constructor.
    fn super_call(&mut self, arguments: Vec<Value>, resume: usize) -> JsResult<bool> {
        let parent = self
            .frame
            .callee
            .as_ref()
            .and_then(Function::parent)
            .cloned()
            .ok_or_else(|| JsError::runtime("`super(...)` has no parent class"))?;
        let new_target = self
            .frame
            .new_target
            .clone()
            .ok_or_else(|| JsError::runtime("`super(...)` outside a construction"))?;
        if parent.template().is_none() {
            // A host constructor such as `Error` builds the instance, which
            // then takes the derived class's prototype.
            let instance = parent.construct(&arguments)?;
            if let Value::Object(object) | Value::Array(object) = &instance {
                object.set_prototype(prototype_of(&new_target));
            }
            if self.frame.this.is_some() {
                return Err(JsError::new("Super constructor may only be called once"));
            }
            self.frame.this = Some(instance.clone());
            self.push(instance);
            return Ok(false);
        }
        self.construct(new_target, parent, arguments, ReturnMode::SuperCall, resume)
    }

    /// Pops `count` call arguments, returning them in call order.
    fn pop_arguments(&mut self, count: u16) -> JsResult<Vec<Value>> {
        let count = usize::from(count);
        let start = self
            .stack
            .len()
            .checked_sub(count)
            .ok_or_else(stack_underflow)?;
        Ok(self.stack.split_off(start))
    }

    /// Pops the array that holds the arguments of a spread call, returning
    /// them in call order.
    fn pop_spread_arguments(&mut self) -> JsResult<Vec<Value>> {
        match self.pop()? {
            array @ Value::Array(_) => spread_values(&array),
            _ => Err(JsError::runtime(
                "bytecode spread arguments are not an array",
            )),
        }
    }

    /// Pops the value after `extends`, which must be a constructor.
    fn pop_superclass(&mut self) -> JsResult<Function> {
        match self.pop()? {
            Value::Function(function)
                if function
                    .template()
                    .is_none_or(|template| template.kind.is_constructor()) =>
            {
                Ok(function)
            }
            other => Err(JsError::new(format!(
                "Class extends value `{other}` is not a constructor"
            ))),
        }
    }

    /// Calls `callee` with `this` bound to `receiver`.
    ///
    /// Host functions finish immediately and push their result. A bytecode
    /// function gets a new frame; the return value tells the run loop to
    /// switch to it.
    fn call(
        &mut self,
        callee: Value,
        receiver: Value,
        arguments: Vec<Value>,
        resume: usize,
    ) -> JsResult<bool> {
        // Bound functions and `Function.prototype.call` / `apply` run their
        // target in this VM, so the step budget, call depth, and exception
        // handlers keep applying.
        let (callee, receiver, arguments) = unwrap_indirect_call(callee, receiver, arguments)?;
        let Value::Function(function) = callee else {
            log::debug!("call target is not a function");
            if let Some(name) = self
                .globals
                .as_ref()
                .and_then(|globals| globals.bytecode_name_for_value(&callee))
            {
                return Err(JsError::with_context(
                    JsErrorCategory::Runtime,
                    format!("`{name}` is not a function"),
                    "function call",
                ));
            }
            return Err(JsError::with_context(
                JsErrorCategory::Runtime,
                format!("`{callee}` is not a function"),
                "function call",
            ));
        };
        let Some(template) = function.template().cloned() else {
            log::trace!("calling host function with {} arguments", arguments.len());
            return match function.call_host(&receiver, &arguments) {
                Some(result) => {
                    self.push(result?);
                    Ok(false)
                }
                None => {
                    log::warn!("bytecode VM cannot call a tree-walk function");
                    Err(JsError::runtime(
                        "the bytecode VM cannot call functions from the tree-walk evaluator",
                    ))
                }
            };
        };
        log::trace!(
            "calling `{}` with {} arguments at depth {}",
            template.name,
            arguments.len(),
            self.callers.len() + 1
        );
        if template.kind.is_class() {
            return Err(JsError::with_context(
                JsErrorCategory::Runtime,
                format!(
                    "Class constructor `{}` cannot be invoked without `new`",
                    template.name
                ),
                "function call",
            ));
        }
        if template.is_async || template.is_generator {
            let (call_receiver, method_without_receiver) =
                self.call_receiver(&function, &template, receiver);
            let captures = function
                .captures()
                .map(|captures| captures.as_ref().clone())
                .unwrap_or_default();
            let frame = Frame {
                chunk: Arc::clone(&template.chunk),
                this: call_receiver,
                method_without_receiver,
                arguments,
                callee: Some(function),
                captures,
                mode: ReturnMode::Call,
                ..Frame::default()
            };
            let value = if template.is_generator {
                coroutine::start_generator(frame)
            } else {
                coroutine::start_async(frame)
            };
            self.push(value);
            return Ok(false);
        }
        // Hot, capture-free functions may run in the optimized tier; any
        // decline or absence of an engine leaves the call to the VM.
        let optimizable = function
            .captures()
            .is_none_or(|captures| captures.is_empty());
        let profile = match self.profile_call(
            &function,
            &template,
            optimizable,
            &receiver,
            &arguments,
            resume,
        )? {
            Profiled::Completed(value) => {
                self.push(value);
                return Ok(false);
            }
            // The optimized call left frames running; switch to them.
            Profiled::Resumed => return Ok(true),
            Profiled::Run(profile) => profile,
        };
        let (call_receiver, method_without_receiver) =
            self.call_receiver(&function, &template, receiver);
        let captures = function
            .captures()
            .map(|captures| captures.as_ref().clone())
            .unwrap_or_default();
        self.enter(
            Frame {
                chunk: Arc::clone(&template.chunk),
                this: call_receiver,
                method_without_receiver,
                arguments,
                callee: Some(function),
                captures,
                mode: ReturnMode::Call,
                profile,
                ..Frame::default()
            },
            resume,
        )?;
        Ok(true)
    }

    /// The `this` value and receiver-less flag the frame of a plain call of
    /// `function` gets, from the call's `receiver`.
    fn call_receiver(
        &self,
        function: &Function,
        template: &FunctionTemplate,
        receiver: Value,
    ) -> (Option<Value>, bool) {
        let method_without_receiver = template.kind == CallableKind::Function
            && self
                .globals
                .as_ref()
                .and_then(|globals| globals.host_global_name(&receiver))
                .is_some_and(|name| name == "object");
        let call_receiver = if template.kind == CallableKind::Arrow {
            Some(function.lexical_this().unwrap_or(Value::Undefined))
        } else if template.kind == CallableKind::Function {
            (!method_without_receiver).then(|| match (&receiver, &self.globals) {
                // Sloppy-mode functions called without a receiver see the
                // global object.
                (Value::Undefined | Value::Null, Some(globals)) if !template.strict => {
                    globals.global_this()
                }
                _ => receiver,
            })
        } else {
            Some(receiver)
        };
        (call_receiver, method_without_receiver)
    }

    /// Starts constructing with `function`, which is `new_target` for `new`
    /// and the parent class for `super(...)`.
    ///
    /// The instance is created here for base constructors and plain
    /// functions, with `new_target.prototype` as its prototype. A derived
    /// constructor starts without `this` and gets it from `super(...)`.
    fn construct(
        &mut self,
        new_target: Function,
        mut function: Function,
        arguments: Vec<Value>,
        mode: ReturnMode,
        resume: usize,
    ) -> JsResult<bool> {
        let mut template = function
            .template()
            .cloned()
            .ok_or_else(|| not_a_constructor(&Value::Function(function.clone())))?;
        // An implicit derived constructor just forwards to its parent.
        while template.kind == CallableKind::DefaultDerivedConstructor {
            function = function
                .parent()
                .cloned()
                .ok_or_else(|| JsError::runtime("derived class has no parent"))?;
            let Some(parent) = function.template().cloned() else {
                // A host constructor at the root of the chain builds the
                // instance, which takes `new_target`'s prototype.
                let instance = function.construct(&arguments)?;
                if let Value::Object(object) | Value::Array(object) = &instance {
                    object.set_prototype(prototype_of(&new_target));
                }
                if mode == ReturnMode::SuperCall {
                    if self.frame.this.is_some() {
                        return Err(JsError::new("Super constructor may only be called once"));
                    }
                    self.frame.this = Some(instance.clone());
                }
                self.push(instance);
                return Ok(false);
            };
            template = parent;
        }
        if !template.kind.is_constructor() {
            return Err(not_a_constructor(&Value::Function(function)));
        }
        let this = match template.kind {
            CallableKind::DerivedConstructor => None,
            _ => Some(Value::Object(Object::with_prototype(prototype_of(
                &new_target,
            )))),
        };
        let captures = function
            .captures()
            .map(|captures| captures.as_ref().clone())
            .unwrap_or_default();
        self.enter(
            Frame {
                chunk: Arc::clone(&template.chunk),
                this,
                arguments,
                callee: Some(function),
                new_target: Some(new_target),
                captures,
                mode,
                ..Frame::default()
            },
            resume,
        )?;
        Ok(true)
    }

    /// Suspends the running frame, to resume at `resume`, and starts `frame`.
    fn enter(&mut self, mut frame: Frame, resume: usize) -> JsResult<()> {
        if self.callers.len() + 1 >= self.call_depth_limit {
            log::warn!(
                "call depth limit of {} reached in the bytecode VM",
                self.call_depth_limit
            );
            return Err(JsError::with_context(
                JsErrorCategory::Limit,
                "Maximum call stack size exceeded",
                "bytecode call depth",
            ));
        }
        frame.stack_base = self.stack.len();
        frame.resume = 0;
        self.frame.resume = resume;
        let caller = std::mem::replace(&mut self.frame, frame);
        self.callers.push(caller);
        Ok(())
    }

    /// Ends the running frame, delivering its result to the caller.
    ///
    /// Constructors follow JavaScript's return rule: returning an object
    /// replaces the new instance, while returning anything else yields the
    /// instance (`this`) instead.
    fn finish_frame(&mut self) -> JsResult<()> {
        let returned = if self.stack.len() > self.frame.stack_base {
            self.stack.pop().unwrap_or(Value::Undefined)
        } else {
            Value::Undefined
        };
        self.stack.truncate(self.frame.stack_base);
        let caller = self
            .callers
            .pop()
            .ok_or_else(|| JsError::runtime("bytecode call stack underflow"))?;
        let finished = std::mem::replace(&mut self.frame, caller);
        // Handlers of the finished frame cannot outlive it.
        while self
            .handlers
            .last()
            .is_some_and(|handler| handler.frame_depth > self.callers.len())
        {
            self.handlers.pop();
        }
        let result = match finished.mode {
            ReturnMode::Call => returned,
            ReturnMode::Construct | ReturnMode::SuperCall => {
                constructed_value(&finished, returned)?
            }
        };
        if finished.mode == ReturnMode::SuperCall {
            if self.frame.this.is_some() {
                return Err(JsError::new("Super constructor may only be called once"));
            }
            self.frame.this = Some(result.clone());
        }
        self.push(result);
        Ok(())
    }

    fn next_loop_iteration(&mut self) -> JsResult<()> {
        if let Some(profile) = &self.frame.profile {
            profile.record_loop_iteration();
        }
        if self.loop_iterations_remaining == 0 {
            log::warn!("loop iteration limit reached in the bytecode VM");
            return Err(JsError::with_context(
                crate::JsErrorCategory::Limit,
                "Script exceeded the loop iteration limit",
                if self.persistent_globals {
                    "while loop iteration"
                } else {
                    "bytecode loop iteration"
                },
            ));
        }
        self.loop_iterations_remaining -= 1;
        Ok(())
    }

    fn pop(&mut self) -> JsResult<Value> {
        self.stack.pop().ok_or_else(stack_underflow)
    }

    fn peek(&self) -> JsResult<&Value> {
        self.stack.last().ok_or_else(stack_underflow)
    }

    /// The binding slot `target` addresses. The slot shares its value cell,
    /// so writes through the returned handle update the binding.
    fn slot(&self, target: Target, slot: u16) -> JsResult<Slot> {
        let bottom = self.callers.first().unwrap_or(&self.frame);
        let scopes = match target {
            Target::Global => &bottom.scopes,
            Target::Local(_) => &self.frame.scopes,
        };
        // A nested VM (running a callback or a resumed coroutine) has no
        // program frame of its own at the bottom.
        if matches!(target, Target::Global) && (scopes.is_empty() || bottom.callee.is_some()) {
            // A nested VM running a callback of the program.
            return PROGRAM_SCOPE.with(|program| {
                program
                    .borrow()
                    .as_ref()
                    .and_then(|scope| scope.get(usize::from(slot)).cloned())
                    .ok_or_else(|| JsError::runtime("bytecode global scope is unavailable"))
            });
        }
        let index = scope_index(scopes.len(), target)?;
        scopes
            .get(index)
            .and_then(|scope| scope.get(usize::from(slot)))
            .cloned()
            .ok_or_else(|| JsError::runtime("bytecode binding slot is invalid"))
    }

    fn slot_mut(&mut self, target: Target, slot: u16) -> JsResult<&mut Slot> {
        let scopes = match target {
            Target::Global => match self.callers.first_mut() {
                Some(program) => &mut program.scopes,
                None => &mut self.frame.scopes,
            },
            Target::Local(_) => &mut self.frame.scopes,
        };
        let index = scope_index(scopes.len(), target)?;
        scopes
            .get_mut(index)
            .and_then(|scope| scope.get_mut(usize::from(slot)))
            .ok_or_else(|| JsError::runtime("bytecode binding slot is invalid"))
    }

    fn binding_name<'a>(&self, name: u16, chunk: &'a Chunk) -> JsResult<&'a str> {
        chunk
            .names
            .get(usize::from(name))
            .map(String::as_str)
            .ok_or_else(|| JsError::runtime("bytecode binding name is invalid"))
    }

    fn declare(
        &mut self,
        target: Target,
        slot: u16,
        kind: crate::ast::VarKind,
        name: u16,
        chunk: &Chunk,
    ) -> JsResult<()> {
        let _ = self.binding_name(name, chunk)?;
        let is_program_scope = matches!(target, Target::Global)
            && self.callers.is_empty()
            && self.frame.callee.is_none();
        let entry = self.slot_mut(target, slot)?;
        entry.kind = Some(kind);
        if kind == crate::ast::VarKind::Var {
            *entry.value.lock().unwrap() = Some(Value::Undefined);
        }
        if is_program_scope {
            PROGRAM_SCOPE.with(|program| {
                if let Some(entry) = program
                    .borrow_mut()
                    .as_mut()
                    .and_then(|scope| scope.get_mut(usize::from(slot)))
                {
                    entry.kind = Some(kind);
                }
            });
        }
        Ok(())
    }

    fn load(&self, target: Target, slot: u16, name: u16, chunk: &Chunk) -> JsResult<Value> {
        let value = self.slot(target, slot)?.value.lock().unwrap().clone();
        match value {
            Some(value) => Ok(value),
            None => {
                let name = self.binding_name(name, chunk)?;
                Err(JsError::new(format!(
                    "Cannot access `{name}` before initialization"
                )))
            }
        }
    }

    fn initialize(
        &mut self,
        target: Target,
        slot: u16,
        value: Value,
        name: u16,
        chunk: &Chunk,
    ) -> JsResult<()> {
        let entry = self.slot(target, slot)?;
        let mut cell = entry.value.lock().unwrap();
        if cell.is_some() && entry.kind == Some(crate::ast::VarKind::Const) {
            let name = self.binding_name(name, chunk)?;
            return Err(JsError::new(format!("Assignment to constant `{name}`")));
        }
        *cell = Some(value);
        Ok(())
    }

    fn store(
        &mut self,
        target: Target,
        slot: u16,
        value: Value,
        name: u16,
        chunk: &Chunk,
    ) -> JsResult<()> {
        let entry = self.slot(target, slot)?;
        let mut cell = entry.value.lock().unwrap();
        if cell.is_none() {
            let name = self.binding_name(name, chunk)?;
            return Err(JsError::new(format!(
                "Cannot access `{name}` before initialization"
            )));
        }
        if entry.kind == Some(crate::ast::VarKind::Const) {
            let name = self.binding_name(name, chunk)?;
            return Err(JsError::new(format!("Assignment to constant `{name}`")));
        }
        *cell = Some(value);
        Ok(())
    }
}

/// Position in a frame's scope list of the scope `target` addresses.
fn scope_index(scope_count: usize, target: Target) -> JsResult<usize> {
    match target {
        Target::Global => {
            if scope_count == 0 {
                Err(JsError::runtime("bytecode global scope is unavailable"))
            } else {
                Ok(0)
            }
        }
        Target::Local(depth) => scope_count
            .checked_sub(1 + usize::from(depth))
            .ok_or_else(|| JsError::runtime("bytecode scope depth is invalid")),
    }
}

fn function_template(chunk: &Chunk, index: u16) -> JsResult<Arc<FunctionTemplate>> {
    chunk
        .functions
        .get(usize::from(index))
        .cloned()
        .ok_or_else(|| JsError::runtime("bytecode function index is invalid"))
}

/// The object a constructor's instances inherit from, if it has one.
fn prototype_of(constructor: &Function) -> Option<Object> {
    match constructor.get_own("prototype") {
        Some(Value::Object(prototype) | Value::Array(prototype)) => Some(prototype),
        _ => None,
    }
}

fn not_a_constructor(value: &Value) -> JsError {
    JsError::with_context(
        JsErrorCategory::Runtime,
        format!("`{value}` is not a constructor"),
        "new expression",
    )
}

/// Applies the constructor return rules to a finished construction frame.
fn constructed_value(frame: &Frame, returned: Value) -> JsResult<Value> {
    if matches!(
        returned,
        Value::Object(_) | Value::Array(_) | Value::Function(_)
    ) {
        return Ok(returned);
    }
    let derived = frame
        .callee
        .as_ref()
        .and_then(Function::template)
        .is_some_and(|template| template.kind == CallableKind::DerivedConstructor);
    if derived && returned != Value::Undefined {
        return Err(JsError::new(
            "Derived constructors may only return an object or undefined",
        ));
    }
    frame.this.clone().ok_or_else(|| {
        JsError::new("Must call super constructor in derived class before returning from derived constructor")
    })
}

fn validate_jump(target: usize, chunk: &Chunk, offset: usize) -> JsResult<()> {
    if target > chunk.code.len() {
        return Err(bytecode_error(
            chunk,
            offset,
            "bytecode jump target is invalid",
        ));
    }
    Ok(())
}

fn stack_underflow() -> JsError {
    log::error!("bytecode operand stack underflow");
    JsError::runtime("bytecode operand stack underflow")
}

fn bytecode_error(chunk: &Chunk, offset: usize, message: &'static str) -> JsError {
    log::error!("invalid bytecode at offset {offset}: {message}");
    let error = JsError::runtime(message);
    chunk
        .location(offset)
        .map_or(error.clone(), |location| error.with_location(location))
}

/// Reads the string constant naming a property.
fn property_name(chunk: &Chunk, index: u16) -> JsResult<String> {
    match chunk.constants.get(usize::from(index)) {
        Some(Value::String(name)) => Ok(name.clone()),
        _ => Err(JsError::runtime(
            "bytecode property name constant is invalid",
        )),
    }
}

/// Reads a property of any value, following prototype chains and then the
/// intrinsic prototype for the value's kind (`Array.prototype`,
/// `Function.prototype`, `String.prototype`, ...).
///
/// A missing property reads as `undefined`. Reading a property of `null`
/// or `undefined` is an error.
fn load_property(target: &Value, key: &str) -> JsResult<Value> {
    get_value_property(target, key)
}

/// Resolves bound functions and calls through `Function.prototype.call` /
/// `apply` to the function they ultimately invoke, with its receiver and
/// arguments.
fn unwrap_indirect_call(
    mut callee: Value,
    mut receiver: Value,
    mut arguments: Vec<Value>,
) -> JsResult<(Value, Value, Vec<Value>)> {
    // Bounded so a pathological chain cannot loop for long.
    for _ in 0..64 {
        let Value::Function(function) = &callee else {
            break;
        };
        if let Some(bound) = function.bound_parts() {
            let mut all = bound.arguments.clone();
            all.extend(arguments);
            arguments = all;
            receiver = bound.this.clone();
            callee = Value::Function(bound.target.clone());
            continue;
        }
        let is_call = *function == crate::runtime::function_call_intrinsic();
        let is_apply = !is_call && *function == crate::runtime::function_apply_intrinsic();
        if !(is_call || is_apply) || !matches!(receiver, Value::Function(_)) {
            break;
        }
        let target = std::mem::replace(&mut receiver, Value::Undefined);
        let mut rest = arguments.into_iter();
        receiver = rest.next().unwrap_or(Value::Undefined);
        arguments = if is_call {
            rest.collect()
        } else {
            crate::runtime::apply_argument_list(rest.next().as_ref())?
        };
        callee = target;
    }
    Ok((callee, receiver, arguments))
}

/// The error for calling `object.name(...)` when that property is not a
/// function.
fn not_a_method(name: &str) -> JsError {
    JsError::with_context(
        JsErrorCategory::Runtime,
        format!("`object.{name}` is not a function"),
        "function call",
    )
}

/// Appends `value` to the array literal being built, which must be an array.
fn append_to_array(array: &Value, value: Value) -> JsResult<()> {
    let Value::Array(array) = array else {
        return Err(JsError::runtime(
            "bytecode array append target is not an array",
        ));
    };
    let length = array_len(array);
    set_array_property(array, &length.to_string(), value)
}

fn store_property(target: &Value, key: String, value: &Value) -> JsResult<()> {
    set_value_property(target, key, value.clone())
}

/// Creates an array holding `values` in order.
fn new_array(values: Vec<Value>) -> Object {
    let array = Object::new();
    let length = values.len();
    for (index, value) in values.into_iter().enumerate() {
        array.set(index.to_string(), value);
    }
    array.set("length", Value::Number(length as f64));
    array
}

/// `value[Symbol.iterator]()`: the iterator object of an iterable value.
pub(crate) fn get_iterator(value: &Value) -> JsResult<Value> {
    let method = get_value_property(value, "@@iterator")?;
    let Value::Function(method) = method else {
        return Err(JsError::new(format!("`{value}` is not iterable")));
    };
    crate::runtime::intrinsics::call_function(&method, value.clone(), &[])
}
