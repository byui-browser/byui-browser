//! JavaScript engine: parser, AST, bytecode compiler, interpreter/VM, GC.
//!
//! **Owning team**: JavaScript Engine Team
//!
//! Owns the VM and values. DOM bindings live in `webapis`, not here.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod ast;
pub mod bytecode;
pub mod jit;
pub mod lexer;
pub mod parser;
pub mod runtime;
mod stack;
pub mod vm;

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

pub use runtime::{
    Function, HostGetter, HostPropertyDeleter, HostPropertyGetter, HostPropertyKeys,
    HostPropertySetter, HostSetter, MAX_ARRAY_LENGTH, Object, WeakObject,
};
pub use vm::Vm;

/// A JavaScript value produced by evaluation or passed to host functions.
///
/// Primitive variants own their data. [`Value::Function`] and
/// [`Value::Object`] and [`Value::Array`] are reference handles: cloning the value shares the same
/// function or property table, and `==`/`===` compare them by identity.
///
/// Symbols are represented by identity-bearing object handles rather than a
/// distinct primitive variant. Well-known iterator keys are supported by the
/// runtime; automatic resource disposal and other symbol-keyed built-ins are
/// not modeled. Bigints and other built-in object kinds remain unsupported.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// The `undefined` value.
    Undefined,
    /// The `null` value.
    Null,
    /// A boolean.
    Boolean(bool),
    /// An IEEE 754 double-precision number, as used by all JS numbers.
    Number(f64),
    /// An owned string.
    String(String),
    /// A callable function, compared by identity.
    Function(Function),
    /// A plain object with string-keyed properties, compared by identity.
    /// See [`Object`] for its sharing rules and limitations.
    Object(Object),
    /// An array with JavaScript index properties and a `length` property.
    Array(Object),
}

/// Formats the value as JavaScript's `ToString` would, so numbers print as
/// `1`, `1e+21`, or `Infinity` rather than using Rust float formatting.
impl fmt::Display for Value {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Undefined => formatter.write_str("undefined"),
            Self::Null => formatter.write_str("null"),
            Self::Boolean(value) => write!(formatter, "{value}"),
            Self::Number(number) => formatter.write_str(&runtime::number_to_string(*number)),
            Self::String(text) => formatter.write_str(text),
            Self::Function(function) => write!(formatter, "{function}"),
            Self::Object(object) => write!(formatter, "{object}"),
            Self::Array(array) => formatter.write_str(&runtime::array_to_string(array)),
        }
    }
}

/// The broad category of a JavaScript engine error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsErrorCategory {
    /// The source could not be parsed.
    Syntax,
    /// The program performed an invalid operation.
    Runtime,
    /// The program exceeded a configured execution limit.
    Limit,
    /// A registered host function reported a failure.
    Host,
    /// A script threw a value that no `catch` clause handled. The value is in
    /// [`JsError::thrown`].
    Thrown,
    /// The optimized tier broke its contract, for example by returning an
    /// inconsistent deoptimization state. The VM refused to run the state,
    /// so no script code ran in it. Scripts cannot catch this error.
    Jit,
}

impl JsErrorCategory {
    /// Whether a script's `catch` clause and `finally` block can observe
    /// errors of this category.
    ///
    /// Runtime, host, and thrown errors are exceptions. Syntax errors never
    /// occur while running, and limit errors end the script immediately, so
    /// a script cannot swallow an exhausted budget or run more code after it.
    pub fn is_catchable(self) -> bool {
        matches!(self, Self::Runtime | Self::Host | Self::Thrown)
    }
}

/// Errors raised while parsing, evaluating, or invoking host functions.
///
/// Equality compares what failed (category, message, context, and thrown
/// value), not where: [`Self::location`] and [`Self::script`] are
/// diagnostics that depend on the execution engine, so an error from the
/// bytecode VM equals the same error from the tree-walk interpreter.
#[derive(Clone, Debug)]
pub struct JsError {
    /// The broad category of the failure.
    pub category: JsErrorCategory,
    /// Human-readable description of the failure.
    pub message: String,
    /// The interpreter operation that failed, when known.
    pub context: Option<String>,
    /// Bytecode source location where the failure occurred, when available.
    ///
    /// Runtime errors raised while running bytecode compiled from source get
    /// the location of the nearest call, `new`, or property read at or
    /// before the failing instruction.
    pub location: Option<bytecode::SourceLocation>,
    /// The name (usually the URL) of the script [`Self::location`] refers
    /// to, when the host named it (see [`Realm::evaluate_named_script`]).
    ///
    /// Shared rather than owned to keep the error small.
    pub script: Option<Arc<str>>,
    /// The exact value a script threw, for [`JsErrorCategory::Thrown`]
    /// errors, so the host can inspect it. It is `None` for every other
    /// category.
    pub thrown: Option<Value>,
}

impl PartialEq for JsError {
    fn eq(&self, other: &Self) -> bool {
        self.category == other.category
            && self.message == other.message
            && self.context == other.context
            && self.thrown == other.thrown
    }
}

impl JsError {
    /// Creates the error for an uncaught `throw` of `value`.
    ///
    /// Host functions may also return it to throw an arbitrary value into
    /// the calling script, where `catch` receives `value` unchanged.
    pub fn thrown(value: Value) -> Self {
        Self {
            category: JsErrorCategory::Thrown,
            message: format!("Uncaught {}", describe_thrown(&value)),
            context: Some("throw statement".into()),
            location: None,
            script: None,
            thrown: Some(value),
        }
    }

    /// Returns the value a `catch` clause receives for this error.
    ///
    /// A thrown value is returned unchanged. Any other catchable error
    /// becomes a new object with a string `name` (`"Error"` for runtime
    /// errors, `"HostError"` for host errors), a string `message`, and a
    /// `stack` naming the source position when known, which
    /// inherits from `Error.prototype` so `e instanceof Error` holds.
    pub fn into_caught_value(self) -> Value {
        if let Some(value) = self.thrown {
            return value;
        }
        let object = Object::with_prototype(Some(runtime::errors::kind_prototype("Error")));
        let name = match self.category {
            JsErrorCategory::Host => "HostError",
            _ => "Error",
        };
        object.set("name", Value::String(name.into()));
        object.set("message", Value::String(self.message.clone()));
        let mut stack = format!("{name}: {}", self.message);
        if let Some(position) = self.source_position() {
            stack.push_str(&format!("\n    at {position}"));
        }
        object.set("stack", Value::String(stack));
        object.set_enumerable("stack", false);
        object.set_origin(self);
        Value::Object(object)
    }

    /// Creates the error for a script that throws `value` again.
    ///
    /// The object a `catch` clause received for an engine error is turned
    /// back into that error, so a `finally` block or a `catch (e) { throw e }`
    /// does not change the category, message, or context of what the host
    /// finally sees. Every other value becomes [`JsError::thrown`].
    pub(crate) fn rethrown(value: Value) -> Self {
        if let Value::Object(object) = &value
            && let Some(original) = object.origin()
        {
            return original;
        }
        Self::thrown(value)
    }

    /// Creates an error carrying `message`.
    pub fn new(message: impl Into<String>) -> Self {
        Self::runtime(message)
    }

    /// Creates a runtime error carrying `message`.
    pub fn runtime(message: impl Into<String>) -> Self {
        Self {
            category: JsErrorCategory::Runtime,
            message: message.into(),
            context: None,
            location: None,
            script: None,
            thrown: None,
        }
    }

    /// Creates a categorized error with an interpreter operation as context.
    pub fn with_context(
        category: JsErrorCategory,
        message: impl Into<String>,
        context: impl Into<String>,
    ) -> Self {
        Self {
            category,
            message: message.into(),
            context: Some(context.into()),
            location: None,
            script: None,
            thrown: None,
        }
    }

    /// Associates this error with a bytecode source location.
    pub fn with_location(mut self, location: bytecode::SourceLocation) -> Self {
        self.location = Some(location);
        self
    }

    /// Where the error happened as `script:line:column` (or `line:column`
    /// for an unnamed script), when known.
    pub fn source_position(&self) -> Option<String> {
        let location = self.location?;
        Some(match &self.script {
            Some(script) => format!("{script}:{}:{}", location.line, location.column),
            None => format!("{}:{}", location.line, location.column),
        })
    }

    /// The message followed by ` (at script:line:column)` when the
    /// location is known, for logs and consoles.
    pub fn describe(&self) -> String {
        match self.source_position() {
            Some(position) => format!("{} (at {position})", self.message),
            None => self.message.clone(),
        }
    }
}

impl fmt::Display for JsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for JsError {}

/// Renders a thrown value for an uncaught-exception message: an object with a
/// string `message` reads as `name: message`, anything else as `ToString`.
fn describe_thrown(value: &Value) -> String {
    if let Value::Object(object) = value
        && let Some(Value::String(message)) = object.get("message")
    {
        return match object.get("name") {
            Some(Value::String(name)) => format!("{name}: {message}"),
            _ => message,
        };
    }
    value.to_string()
}

/// Result type used throughout the engine, failing with [`JsError`].
pub type JsResult<T> = Result<T, JsError>;

/// Matches a JavaScript regular-expression pattern against an entire string.
///
/// The `pattern` uses the engine's supported ECMAScript regular-expression
/// syntax and is implicitly anchored at both ends, matching HTML's `pattern`
/// constraint semantics. Invalid patterns return an error so callers can
/// apply the host API's invalid-pattern behavior. This helper does not expose
/// mutable `RegExp` state or JavaScript objects.
pub fn matches_regexp_pattern(pattern: &str, input: &str) -> Result<bool, String> {
    runtime::regexp::matches_pattern(pattern, input)
}

/// Selects the execution engine used by [`eval_with_mode`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExecutionMode {
    /// Use bytecode when compilation supports the program, otherwise evaluate
    /// it with the tree-walk interpreter.
    #[default]
    Automatic,
    /// Always use the tree-walk interpreter.
    Interpreter,
    /// Require bytecode compilation; unsupported syntax is returned as an
    /// ordinary runtime error instead of falling back.
    Bytecode,
}

/// A Rust function that can be exposed as a JavaScript global.
pub type HostFunction = Arc<dyn Fn(&[Value]) -> JsResult<Value> + Send + Sync>;

/// A JavaScript execution realm with a table of host-provided globals.
///
/// A realm is a persistent global environment. Every [`Realm::evaluate_script`]
/// call runs against the same globals, so a `var`, function, `let`, or `const`
/// declared by one script is visible to later scripts, and host globals and
/// script globals resolve through the same environment. Separate realms share
/// no script state. Function bodies and blocks keep their own scopes.
///
/// Redeclaration rules, checked before a script runs so a failing script
/// declares nothing:
/// - `var` and function declarations may repeat across scripts; a repeated
///   `var` without an initializer keeps its value.
/// - `let` and `const` may not repeat a global `let`/`const`, `var`, or
///   function name, nor repeat a name within one script.
/// - `var` or a function may not redeclare a global `let`/`const`.
/// - `let`/`const` may shadow a host global that no script has redeclared;
///   the host global stays reachable through [`Realm::call_global`].
/// - Assigning to a global name changes the persistent binding, and
///   assigning to a name that is neither declared nor a property of the
///   global object is still an error (no implicit globals are created).
///
/// A script that throws keeps the effects that ran before the error, and its
/// `let`/`const` names stay uninitialized afterwards. Use
/// [`Realm::reset_script_state`] to start a new document. Modules, imports,
/// workers, and sharing state between realms are not supported.
///
/// The global object is the object bound to the `globalThis` global. A realm
/// starts with its own; a host may register another object (such as a
/// browser's `window`) under `globalThis` to replace it, and that object then
/// receives every existing and later global as a property. The global object
/// is:
/// - `this` in top-level script code and in sloppy-mode functions called
///   without a receiver (`"use strict"` functions see `undefined`);
/// - the fallback for global names: a name with no binding reads, and
///   assigns to, the global object's property of that name;
/// - kept in step with top-level `var` and function bindings, which are
///   copied onto it when they are initialized or assigned. A script writing
///   `globalThis.name` directly does not update an existing `var name`.
pub struct Realm {
    functions: HashMap<String, HostFunction>,
    values: HashMap<String, Value>,
    limits: runtime::ExecutionLimits,
    globals: runtime::GlobalState,
    vm: Arc<std::sync::Mutex<Vm>>,
    execution_lock: Arc<std::sync::Mutex<()>>,
    jit: Option<jit::JitEngine>,
}

/// A cloneable handle that evaluates scripts in the same persistent globals
/// as its originating realm. It is used by asynchronous host callbacks.
#[derive(Clone)]
pub struct ScriptEvaluator {
    globals: runtime::GlobalState,
    vm: Arc<std::sync::Mutex<Vm>>,
    execution_lock: Arc<std::sync::Mutex<()>>,
}

impl fmt::Debug for ScriptEvaluator {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ScriptEvaluator")
            .finish_non_exhaustive()
    }
}

impl Default for Realm {
    fn default() -> Self {
        Self::new()
    }
}

impl Realm {
    /// Creates a realm with no registered globals.
    pub fn new() -> Self {
        Self {
            functions: HashMap::new(),
            values: HashMap::new(),
            limits: runtime::ExecutionLimits::default(),
            globals: runtime::GlobalState::new(),
            vm: Arc::new(std::sync::Mutex::new(Vm::new())),
            execution_lock: Arc::new(std::sync::Mutex::new(())),
            jit: None,
        }
    }

    /// Attaches (or detaches) the engine that selects execution tiers and
    /// caches compiled code for this realm's scripts.
    ///
    /// The engine is shared with every [`ScriptEvaluator`] of this realm.
    /// [`Realm::reset_script_state`] retires all of its compiled code, since
    /// a new document starts from fresh globals.
    pub fn set_jit_engine(&mut self, engine: Option<jit::JitEngine>) {
        self.vm
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .set_jit_engine(engine.clone());
        self.jit = engine;
    }

    /// Sets the profiling and tier-up thresholds for this realm's scripts.
    ///
    /// If an engine is attached, it is replaced by one with `policy`, the
    /// same backend, and an empty cache (counters restart). Otherwise a
    /// profiling-only engine with no backend is attached. See
    /// [`jit::TierPolicy`] for the fields and their defaults.
    pub fn set_jit_policy(&mut self, policy: jit::TierPolicy) {
        let engine = match &self.jit {
            Some(engine) => engine.with_policy(policy),
            None => jit::JitEngine::new(policy),
        };
        self.set_jit_engine(Some(engine));
    }

    /// Chooses whether this realm's hot functions run compiled code, and
    /// reports the outcome.
    ///
    /// `request` is explicit configuration (see [`jit::BackendRequest`];
    /// [`jit::BackendRequest::from_env`] reads the documented
    /// `BYUI_JS_BACKEND` switch). The returned [`jit::BackendReport`] says
    /// which target is active or why none is, so an embedder can log
    /// [`jit::BackendReport::diagnosis`]. An unavailable backend never fails
    /// the realm: scripts keep running in the baseline VM.
    ///
    /// [`jit::BackendRequest::Disabled`] leaves the realm unchanged (a realm
    /// with no engine keeps none; one with an engine keeps it and its
    /// current backend). Otherwise the engine is replaced by one using the
    /// current policy (or the default) and the selected backend, with an empty
    /// cache. Call before running scripts.
    pub fn set_jit_backend(&mut self, request: jit::BackendRequest) -> jit::BackendReport {
        if request == jit::BackendRequest::Disabled {
            let (_, report) = jit::select_backend(request);
            return report;
        }
        let policy = self
            .jit
            .as_ref()
            .map_or_else(jit::TierPolicy::default, jit::JitEngine::policy);
        let (engine, report) = jit::JitEngine::with_requested_backend(policy, request);
        self.set_jit_engine(Some(engine));
        report
    }

    /// The attached engine, if any.
    pub fn jit_engine(&self) -> Option<&jit::JitEngine> {
        self.jit.as_ref()
    }

    /// Discards every binding scripts have declared or reassigned, so the next
    /// [`Realm::evaluate_script`] starts as a new document would.
    ///
    /// Host globals stay registered and are reinstalled with the values they
    /// were registered with. Objects registered as globals are shared handles,
    /// so properties scripts set on them are not undone; register a new
    /// [`Object`] to start clean. Use [`Realm::new`] for a realm with no host
    /// globals at all.
    pub fn reset_script_state(&mut self) {
        log::debug!(
            "resetting script state ({} host functions, {} host values)",
            self.functions.len(),
            self.values.len()
        );
        self.globals = runtime::GlobalState::new();
        let mut vm = Vm::new();
        if let Some(engine) = &self.jit {
            engine.invalidate_all();
            vm.set_jit_engine(Some(engine.clone()));
        }
        self.vm = Arc::new(std::sync::Mutex::new(vm));
        for (name, function) in &self.functions {
            self.globals.install_host(name, host_value(name, function));
        }
        for (name, value) in &self.values {
            self.globals.install_host(name, value.clone());
        }
    }

    /// Registers a host function under a global JavaScript name, replacing
    /// any global previously registered under that name.
    ///
    /// The realm keeps its own reference to `function` and shares it with
    /// every script. Scripts can only reach names that are valid identifiers;
    /// a dotted name such as `localStorage.setItem` is a single global reachable
    /// only through [`Realm::call_global`]. To expose `localStorage.setItem` to
    /// scripts, register an [`Object`] named `localStorage` with a
    /// `setItem` method instead (see [`Realm::register_global_value`]).
    pub fn register_global_function(
        &mut self,
        name: impl Into<String>,
        function: HostFunction,
    ) -> JsResult<()> {
        let name = name.into();
        if name.is_empty() {
            log::warn!("rejected global function registration with an empty name");
            return Err(JsError::new("global function name cannot be empty"));
        }

        log::debug!("registering global function `{name}`");
        self.values.remove(&name);
        self.globals
            .install_host(&name, host_value(&name, &function));
        self.functions.insert(name, function);
        Ok(())
    }

    /// Registers any value, such as an [`Object`] namespace like `console` or
    /// `document`, under a global JavaScript name, replacing any global
    /// previously registered under that name.
    ///
    /// The realm stores `value` and gives each script a clone of it. For an
    /// [`Object`] that clone is the same shared handle, so the host can keep
    /// its own clone to read properties scripts set, and scripts see
    /// properties the host sets between evaluations. Methods are added with
    /// [`Object::set_method`] and receive only their call arguments, not the
    /// object as `this`.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use js::{Object, Realm, Value};
    ///
    /// let console = Object::new();
    /// console.set_method("log", Arc::new(|_| Ok(Value::Undefined)));
    /// let mut realm = Realm::new();
    /// realm.register_global_value("console", Value::Object(console.clone())).unwrap();
    ///
    /// realm.evaluate_script("console.log('hi'); console.level = 2;").unwrap();
    /// assert_eq!(console.get("level"), Some(Value::Number(2.0)));
    /// ```
    pub fn register_global_value(&mut self, name: impl Into<String>, value: Value) -> JsResult<()> {
        let name = name.into();
        if name.is_empty() {
            log::warn!("rejected global value registration with an empty name");
            return Err(JsError::new("global value name cannot be empty"));
        }

        log::debug!("registering global value `{name}` ({})", value_kind(&value));
        self.functions.remove(&name);
        self.globals.install_host(&name, value.clone());
        self.values.insert(name, value);
        Ok(())
    }

    /// Registers a host callback for assignments to an existing host global.
    ///
    /// Reads continue to return the registered global value. Script
    /// assignments call `setter` and leave that value installed, which lets
    /// hosts implement global accessor properties such as `location`.
    pub fn register_global_setter(&mut self, name: &str, setter: HostSetter) -> JsResult<()> {
        self.globals.set_host_setter(name, setter)
    }

    /// Returns the original value registered by the host for `name`.
    ///
    /// This does not read a script reassignment or declaration; it is intended
    /// for host bindings that share state across API registration functions.
    pub fn registered_global_value(&self, name: &str) -> Option<Value> {
        self.values.get(name).cloned()
    }

    /// Calls a global registered with [`Realm::register_global_function`].
    /// Values registered with [`Realm::register_global_value`] are not
    /// callable through this method, even if they are functions.
    pub fn call_global(&self, name: &str, arguments: &[Value]) -> JsResult<Value> {
        let function = self.functions.get(name).ok_or_else(|| {
            log::debug!("call to undefined global function `{name}`");
            JsError::new(format!("global function `{name}` is not defined"))
        })?;
        log::trace!(
            "calling global function `{name}` with {} arguments",
            arguments.len()
        );
        function(arguments)
    }

    /// Replaces the limits used by future script evaluations.
    pub fn set_execution_limits(&mut self, limits: runtime::ExecutionLimits) {
        log::debug!("setting execution limits to {limits:?}");
        self.limits = limits;
    }

    /// Returns the limits used by this realm.
    pub fn execution_limits(&self) -> runtime::ExecutionLimits {
        self.limits
    }

    /// Parses and evaluates a script with the registered host functions in
    /// scope, returning its completion value.
    ///
    /// Supports the same language subset as [`eval`]. Declarations persist in
    /// the realm's globals for later calls; see [`Realm`] for the
    /// redeclaration rules and [`Realm::reset_script_state`] to clear them.
    /// Top-level `this` is the global object, as in a classic script.
    pub fn evaluate_script(&self, source: &str) -> JsResult<Value> {
        self.evaluate_named_script(source, None)
    }

    /// Like [`Self::evaluate_script`], naming the script (usually by its
    /// URL) so runtime errors report it in [`JsError::script`] with their
    /// line and column.
    pub fn evaluate_named_script(&self, source: &str, name: Option<&str>) -> JsResult<Value> {
        let _execution = self
            .execution_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        log::debug!("evaluating script ({} bytes)", source.len());
        let result = parse(source)
            .map_err(|error| syntax_error(&error, name))
            .and_then(|program| {
                evaluate_realm_program(
                    &self.globals,
                    &self.vm,
                    &program,
                    ScriptText { source, name },
                    self.limits,
                    Value::Undefined,
                    false,
                )
            });
        log_outcome("script", &result);
        result
    }

    /// Parses and evaluates source with the supplied global `this` value.
    pub fn evaluate_script_with_this(&self, source: &str, this_value: Value) -> JsResult<Value> {
        let _execution = self
            .execution_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        log::debug!("evaluating script ({} bytes)", source.len());
        let result = parse(source)
            .map_err(|error| syntax_error(&error, None))
            .and_then(|program| {
                evaluate_realm_program(
                    &self.globals,
                    &self.vm,
                    &program,
                    ScriptText { source, name: None },
                    self.limits,
                    this_value,
                    true,
                )
            });
        log_outcome("script", &result);
        result
    }

    /// Returns an evaluator sharing this realm's globals for delayed scripts.
    pub fn script_evaluator(&self) -> ScriptEvaluator {
        ScriptEvaluator {
            globals: self.globals.clone(),
            vm: Arc::clone(&self.vm),
            execution_lock: Arc::clone(&self.execution_lock),
        }
    }
}

impl ScriptEvaluator {
    /// Parses and evaluates source in the originating realm's global scope.
    pub fn evaluate_script(&self, source: &str) -> JsResult<Value> {
        self.evaluate_named_script(source, None)
    }

    /// Like [`Self::evaluate_script`], naming the script for error
    /// locations; see [`Realm::evaluate_named_script`].
    pub fn evaluate_named_script(&self, source: &str, name: Option<&str>) -> JsResult<Value> {
        let _execution = self
            .execution_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let result = parse(source)
            .map_err(|error| syntax_error(&error, name))
            .and_then(|program| {
                evaluate_realm_program(
                    &self.globals,
                    &self.vm,
                    &program,
                    ScriptText { source, name },
                    runtime::ExecutionLimits::default(),
                    Value::Undefined,
                    false,
                )
            });
        log_outcome("delayed script", &result);
        result
    }

    /// Parses and evaluates source with the supplied global `this` value.
    pub fn evaluate_script_with_this(&self, source: &str, this_value: Value) -> JsResult<Value> {
        let _execution = self
            .execution_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let result = parse(source)
            .map_err(|error| syntax_error(&error, None))
            .and_then(|program| {
                evaluate_realm_program(
                    &self.globals,
                    &self.vm,
                    &program,
                    ScriptText { source, name: None },
                    runtime::ExecutionLimits::default(),
                    this_value,
                    true,
                )
            });
        log_outcome("delayed script", &result);
        result
    }

    /// Parses and evaluates source in this realm's global scope without
    /// taking the realm execution lock.
    ///
    /// This is reserved for host callbacks that must run a whole script
    /// synchronously while the realm is already evaluating one, such as an
    /// inline `<script>` element a page script inserts into the document. The
    /// script runs on a fresh bytecode VM that shares the realm's globals, so
    /// its declarations persist like those of [`Realm::evaluate_script`].
    /// Calling it when no script is running is also allowed, but concurrent
    /// callers on other threads are not excluded; use
    /// [`Self::evaluate_script`] there.
    pub fn evaluate_script_reentrant(&self, source: &str) -> JsResult<Value> {
        self.evaluate_named_script_reentrant(source, None)
    }

    /// Like [`Self::evaluate_script_reentrant`], naming the script for
    /// error locations; see [`Realm::evaluate_named_script`].
    pub fn evaluate_named_script_reentrant(
        &self,
        source: &str,
        name: Option<&str>,
    ) -> JsResult<Value> {
        let result = parse(source)
            .map_err(|error| syntax_error(&error, name))
            .and_then(|program| {
                let vm = Arc::new(std::sync::Mutex::new(Vm::new()));
                evaluate_realm_program(
                    &self.globals,
                    &vm,
                    &program,
                    ScriptText { source, name },
                    runtime::ExecutionLimits::default(),
                    Value::Undefined,
                    false,
                )
            });
        log_outcome("re-entrant script", &result);
        result
    }

    /// Invokes a callback while excluding concurrent script evaluation in the
    /// same realm.
    pub fn call(&self, function: &Function, arguments: &[Value]) -> JsResult<Value> {
        self.call_with_this(function, Value::Undefined, arguments)
    }

    /// Invokes a callback with an explicit `this` value in this realm.
    pub fn call_with_this(
        &self,
        function: &Function,
        this_value: Value,
        arguments: &[Value],
    ) -> JsResult<Value> {
        let _execution = self
            .execution_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.call_with_this_reentrant(function, this_value, arguments)
    }

    /// Invokes a callback without taking the realm execution lock.
    ///
    /// This is reserved for host callbacks that run synchronously while the
    /// realm is already evaluating a script, such as a load-event listener.
    pub fn call_with_this_reentrant(
        &self,
        function: &Function,
        this_value: Value,
        arguments: &[Value],
    ) -> JsResult<Value> {
        if function.is_bytecode_function() {
            Vm::call_function_with_globals(
                function.clone(),
                this_value,
                arguments,
                self.globals.clone(),
            )
        } else {
            // Host and bound functions may call back into script (a bound
            // listener's target, a forwarder's method): keep this realm
            // current so those callbacks see its globals.
            runtime::intrinsics::with_globals(Some(self.globals.clone()), || {
                function.call_with_this(this_value, arguments)
            })
        }
    }
}

/// Names the kind of `value` for log messages, without formatting its contents.
fn value_kind(value: &Value) -> &'static str {
    match value {
        Value::Undefined => "undefined",
        Value::Null => "null",
        Value::Boolean(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Function(_) => "function",
        Value::Object(_) => "object",
        Value::Array(_) => "array",
    }
}

/// Logs how an evaluation finished. An uncaught script exception is not an
/// engine fault, so failures are only logged at debug level.
fn log_outcome(what: &str, result: &JsResult<Value>) {
    match result {
        Ok(value) => log::debug!("{what} finished with {}", value_kind(value)),
        Err(error) => log::debug!("{what} failed ({:?}): {}", error.category, error.message),
    }
}

/// Wraps a registered host function as the script-visible function value.
fn host_value(name: &str, function: &HostFunction) -> Value {
    Value::Function(Function::from_host(name, Arc::clone(function)))
}

/// The owned statement and expression tree produced by parsing.
pub use ast::{Program, Statement};

/// Parses source text into an owned [`Program`].
///
/// Uses the subset and semicolon policy documented by [`parser::parse_program`].
/// Syntax errors carry a token index, UTF-8 byte offset, and one-based line and
/// character column. Locations at end of input point just past the source.
pub fn parse(source: &str) -> Result<Program, parser::ParseError> {
    log::trace!("parsing {} bytes of source", source.len());
    let program = parser::parse_source(source).map_err(|mut error| {
        let offset = error.offset.unwrap_or(source.len());
        let prefix = &source[..offset];
        error.offset = Some(offset);
        error.line = Some(prefix.chars().filter(|ch| *ch == '\n').count() + 1);
        error.column = Some(prefix.rsplit('\n').next().unwrap_or("").chars().count() + 1);
        log::debug!(
            "syntax error at line {}, column {} (offset {offset}): {}",
            error.line.unwrap_or(0),
            error.column.unwrap_or(0),
            error.message
        );
        error
    })?;
    log::debug!("parsed {} top-level statements", program.body.len());
    Ok(program)
}

/// Parses and evaluates source text, returning the completion value.
///
/// Parses and evaluates source through the automatic bytecode execution path
/// for every source length. Compilation itself runs on the engine stack with a
/// measured budget, so long scripts stay on the VM instead of falling back to
/// the tree-walk interpreter because of size alone.
///
/// The compiler is invoked once and compiled programs run in [`Vm`]. The
/// automatic mode retains a compatibility fallback for syntax that has not
/// been lowered to bytecode yet; VM runtime and limit errors are never retried
/// in the fallback interpreter.
pub fn eval(source: &str) -> JsResult<Value> {
    eval_with_mode(source, ExecutionMode::Automatic)
}

/// Parses and evaluates source text using caller-provided execution limits.
pub fn eval_with_limits(source: &str, limits: runtime::ExecutionLimits) -> JsResult<Value> {
    eval_with_mode_and_limits(source, ExecutionMode::Automatic, limits)
}

/// Parses and evaluates a script using the selected execution engine.
///
/// `Automatic` compiles once per call and falls back only when the compiler
/// explicitly reports unsupported syntax. VM runtime and limit errors are
/// returned directly. Realm evaluations use the same persistent bytecode
/// global state as host callbacks and only fall back for unsupported syntax.
pub fn eval_with_mode(source: &str, mode: ExecutionMode) -> JsResult<Value> {
    eval_with_mode_and_limits(source, mode, runtime::ExecutionLimits::default())
}

/// Converts a parse failure into a syntax [`JsError`] located at the
/// failing token of the script named `name`.
fn syntax_error(error: &parser::ParseError, name: Option<&str>) -> JsError {
    let mut result =
        JsError::with_context(JsErrorCategory::Syntax, error.to_string(), "parsing script");
    if let (Some(line), Some(column)) = (error.line, error.column) {
        let saturate = |value: usize| u32::try_from(value).unwrap_or(u32::MAX);
        result.location = Some(bytecode::SourceLocation {
            offset: saturate(error.offset.unwrap_or(0)),
            line: saturate(line),
            column: saturate(column),
        });
        result.script = name.map(Arc::from);
    }
    result
}

/// The text of a script being evaluated and the name it is reported under.
#[derive(Clone, Copy)]
struct ScriptText<'a> {
    source: &'a str,
    name: Option<&'a str>,
}

/// Runs a parsed realm script through the persistent VM, retaining the
/// interpreter only for syntax the compiler has not lowered yet.
fn evaluate_realm_program(
    globals: &runtime::GlobalState,
    vm: &Arc<std::sync::Mutex<Vm>>,
    program: &Program,
    script: ScriptText<'_>,
    limits: runtime::ExecutionLimits,
    this_value: Value,
    this_enabled: bool,
) -> JsResult<Value> {
    let result = evaluate_realm_program_once(
        globals,
        vm,
        program,
        script,
        limits,
        this_value,
        this_enabled,
    );
    // Promise jobs queued without a host microtask queue run before the
    // script's evaluation returns, in the realm that queued them.
    runtime::promise::run_pending_jobs();
    result
}

fn evaluate_realm_program_once(
    globals: &runtime::GlobalState,
    vm: &Arc<std::sync::Mutex<Vm>>,
    program: &Program,
    script: ScriptText<'_>,
    limits: runtime::ExecutionLimits,
    this_value: Value,
    this_enabled: bool,
) -> JsResult<Value> {
    // Classic scripts run with the global object as `this` unless the host
    // supplied another value.
    let this_value = if this_enabled {
        this_value
    } else {
        globals.global_this()
    };
    // Prefer the persistent bytecode VM. `TypeofUnresolved` and atomic
    // `instantiate_bytecode_bindings` keep typeof / top-level let/const on
    // this path; the tree-walk remains only for constructs the compiler has
    // not lowered yet.
    let script = Arc::new(bytecode::ScriptSource::new(
        script.name.map(str::to_owned),
        script.source,
    ));
    match bytecode::compile_script(program, script) {
        Ok(chunk) => vm
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .execute_with_globals_and_this(&chunk, limits, globals.clone(), this_value),
        Err(error) if error.is_limit() => Err(JsError::with_context(
            JsErrorCategory::Limit,
            error.to_string(),
            "bytecode compilation",
        )),
        Err(error) if error.is_unsupported() || error.message.starts_with("redeclaration of") => {
            globals.evaluate_with_this(program, limits, this_value)
        }
        Err(error) => Err(JsError::with_context(
            JsErrorCategory::Runtime,
            error.to_string(),
            "compiling script for bytecode execution",
        )),
    }
}

/// Evaluates with an execution mode and caller-provided limits.
pub fn eval_with_mode_and_limits(
    source: &str,
    mode: ExecutionMode,
    limits: runtime::ExecutionLimits,
) -> JsResult<Value> {
    let program = parse(source).map_err(|error| {
        JsError::with_context(JsErrorCategory::Syntax, error.to_string(), "parsing script")
    })?;
    let result = eval_program(&program, source, mode, limits);
    runtime::promise::run_pending_jobs();
    result
}

fn eval_program(
    program: &Program,
    source: &str,
    mode: ExecutionMode,
    limits: runtime::ExecutionLimits,
) -> JsResult<Value> {
    if mode == ExecutionMode::Interpreter {
        return runtime::evaluate_program_with_limits(program, limits);
    }
    let script = Arc::new(bytecode::ScriptSource::new(None, source));
    match bytecode::compile_script(program, script) {
        Ok(chunk) => Vm::new().execute_with_limits(&chunk, limits),
        Err(error) if error.is_limit() => Err(JsError::with_context(
            JsErrorCategory::Limit,
            error.to_string(),
            "bytecode compilation",
        )),
        Err(error) if mode == ExecutionMode::Automatic && error.is_unsupported() => {
            runtime::evaluate_program_with_limits(program, limits)
        }
        Err(error) => Err(JsError::with_context(
            JsErrorCategory::Runtime,
            error.to_string(),
            "compiling script for bytecode execution",
        )),
    }
}
