//! Tree-walk interpreter for parsed programs.
//!
//! Supports expressions, `var`/`let`/`const` declarations, blocks, `if`,
//! `while`, function declarations and expressions with closures, calls, `return`, object
//! literals, and member access (`object.name`, `object[key]`, and assignment
//! to either).
//!
//! Semantics follow ECMAScript where supported: `var` and function
//! declarations are hoisted to the enclosing function or script, `let` and
//! `const` are block scoped and unusable before their declaration runs, and
//! operators use JavaScript type conversions.
//!
//! The conditional, comma, update, compound-assignment, `??`, `typeof`,
//! `void`, `delete`, `in`, `instanceof`, `**`, template, spread, and
//! optional-chaining expression forms are implemented here with the same
//! semantics as the bytecode VM; see `docs/js/expression-forms.md`.
//!
//! Limitations:
//! - Assigning to an undeclared name is an error, as in strict mode.
//! - Member access works on every value except `null` and `undefined`, which
//!   are runtime errors. Reads fall back to the built-in prototype of the
//!   value's kind (`Object.prototype`, `Array.prototype`,
//!   `Function.prototype`, `String.prototype`, ...); see the `intrinsics`
//!   module. Missing properties read as `undefined`. Writing a property of a
//!   primitive is a runtime error. Method calls whose callee is a member
//!   expression receive the object as `this`.
//! - Classes and `super` run only through the bytecode compiler and
//!   [`crate::vm::Vm`]. Script functions have a `prototype` object, and
//!   `new` creates instances inheriting from it. `arguments` is a plain array
//!   (also inside arrow functions, which in JavaScript would inherit it).
//! - There is no garbage collector yet. A function stored in the scope it
//!   closes over forms an `Arc` cycle, so its scope is never freed.
//! - Evaluation runs on a dedicated engine thread with a large stack. Deep
//!   recursion, such as a function that calls itself forever, returns a
//!   "Maximum call stack size exceeded" error once that stack is nearly full,
//!   instead of overflowing the native stack.
//! - Each evaluation has a step budget (see [`DEFAULT_STEP_LIMIT`]), so
//!   endless loops fail with an error instead of running forever.

mod array;
mod array_methods;
pub(crate) mod builtins;
mod collections;
mod conversions;
mod core;
mod data_view;
mod date;
pub(crate) mod errors;
mod expressions;
mod function_builtins;
mod global_functions;
pub(crate) mod intrinsics;
mod json;
pub use json::parse_json;
mod intl;
mod object;
mod object_builtins;
mod operators;
mod primitives;
pub(crate) mod promise;
mod proxy;
pub(crate) mod regexp;
mod string_methods;
mod weak_refs;

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::ast::{
    ArrowBody, AssignmentOperator, BinaryOperator, Expr, LogicalOperator, MemberProperty, Program,
    PropertyKey, Statement, UnaryOperator, UpdateOperator, VarKind,
};
use crate::bytecode::FunctionTemplate;
use crate::stack::{StackGuard, with_engine_stack};
use crate::{HostFunction, JsError, JsResult, Value};
pub use array::MAX_ARRAY_LENGTH;
pub(crate) use array::{array_len, array_to_string, get_array_property, set_array_property};
pub(crate) use conversions::{is_truthy, number_to_string, to_property_key};
pub(crate) use expressions::{copy_data_properties, delete_property, is_nullish, spread_values};
pub(crate) use function_builtins::{
    apply_arguments as apply_argument_list, apply_intrinsic as function_apply_intrinsic,
    call_intrinsic as function_call_intrinsic,
};
pub use object::{
    HostGetter, HostPropertyDeleter, HostPropertyGetter, HostPropertyKeys, HostPropertySetter,
    HostSetter, Object, WeakObject,
};
pub(crate) use operators::{binary, unary};

const STACK_OVERFLOW: &str = "Maximum call stack size exceeded";

const STEP_LIMIT_EXCEEDED: &str = "Script exceeded the evaluation step limit";

/// Steps a script may take by default, where one step is evaluating one
/// statement or expression. This stops scripts such as `while (true) {}`
/// from hanging the engine thread. It is a stand-in for a time-based or
/// host-controlled interrupt, which does not exist yet.
///
/// Real pages need far more than a few million steps for one task: the
/// JavaScript challenge Google Search serves before its results runs a
/// bytecode interpreter that takes 10-20 million steps, so the limit leaves
/// an order of magnitude of headroom (roughly a second or two of work).
pub const DEFAULT_STEP_LIMIT: u64 = 100_000_000;

/// Default maximum number of nested script-function calls.
pub const DEFAULT_CALL_DEPTH_LIMIT: u64 = 1_024;

/// Default maximum number of `while` iterations in one evaluation.
pub const DEFAULT_LOOP_ITERATION_LIMIT: u64 = 1_000_000;

/// Resource limits applied independently to each program evaluation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecutionLimits {
    /// Maximum number of statements and expressions evaluated.
    pub step_limit: u64,
    /// Maximum number of nested script-function calls.
    pub call_depth_limit: u64,
    /// Maximum total number of `while` loop iterations.
    pub loop_iteration_limit: u64,
}

impl Default for ExecutionLimits {
    fn default() -> Self {
        Self {
            step_limit: DEFAULT_STEP_LIMIT,
            call_depth_limit: DEFAULT_CALL_DEPTH_LIMIT,
            loop_iteration_limit: DEFAULT_LOOP_ITERATION_LIMIT,
        }
    }
}

/// Locks a scope. No code panics while holding the lock, so a poisoned lock
/// still holds consistent bindings and is recovered rather than propagated.
trait LockScope {
    fn lock_scope(&self) -> MutexGuard<'_, Scope>;
}

impl LockScope for Mutex<Scope> {
    fn lock_scope(&self) -> MutexGuard<'_, Scope> {
        self.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

struct Binding {
    /// `None` while a `let` or `const` binding is before its declaration.
    value: Option<Value>,
    mutable: bool,
    /// Whether the binding came from `let`, `const`, or a block function.
    lexical: bool,
    /// Whether the host registered this global and no script has declared it
    /// since. A script-level `let`/`const` may shadow a host binding but not a
    /// script-declared one.
    host: bool,
    setter: Option<HostSetter>,
}

/// A shared bytecode binding cell retained by closures.
#[derive(Clone, Debug)]
pub(crate) struct BytecodeCapture {
    pub(crate) value: Arc<Mutex<Option<Value>>>,
    pub(crate) kind: Option<VarKind>,
}

#[derive(Default)]
struct Scope {
    bindings: HashMap<String, Binding>,
    parent: Option<ScopeRef>,
}

type ScopeRef = Arc<Mutex<Scope>>;

fn child_scope(parent: &ScopeRef) -> ScopeRef {
    Arc::new(Mutex::new(Scope {
        bindings: HashMap::new(),
        parent: Some(Arc::clone(parent)),
    }))
}

/// Applies `action` to the nearest binding named `name`.
fn with_binding<T>(
    scope: &ScopeRef,
    name: &str,
    action: impl FnOnce(&mut Binding) -> JsResult<T>,
) -> JsResult<T> {
    let mut current = Arc::clone(scope);
    loop {
        if let Some(binding) = current.lock_scope().bindings.get_mut(name) {
            return action(binding);
        }
        let parent = current.lock_scope().parent.clone();
        match parent {
            Some(parent) => current = parent,
            None => return Err(JsError::new(format!("`{name}` is not defined"))),
        }
    }
}

fn read(scope: &ScopeRef, name: &str) -> JsResult<Value> {
    with_binding(scope, name, |binding| {
        binding.value.clone().ok_or_else(|| uninitialized(name))
    })
}

/// Whether `name` is bound in `scope` or an enclosing one, even if it is
/// still uninitialized.
fn is_declared(scope: &ScopeRef, name: &str) -> bool {
    with_binding(scope, name, |_| Ok(())).is_ok()
}

/// Reads `target[key]` the way a script does; see
/// [`intrinsics::get_value_property`].
fn read_member(target: &Value, key: &str) -> JsResult<Value> {
    intrinsics::get_value_property(target, key)
}

thread_local! {
    static HOST_THIS: RefCell<Value> = const { RefCell::new(Value::Undefined) };
}

/// Runs `body` with `this` visible to host functions through [`host_this`].
pub(crate) fn with_host_this<T>(this: Value, body: impl FnOnce() -> T) -> T {
    HOST_THIS.with(|slot| {
        let previous = std::mem::replace(&mut *slot.borrow_mut(), this);
        let result = body();
        *slot.borrow_mut() = previous;
        result
    })
}

/// Returns an owned handle to the JavaScript receiver of the native callback
/// currently running on this thread. Native prototype methods can use this to
/// validate their receiver and operate on different instances. Outside a native
/// call this is undefined; nested calls restore the previous receiver.
pub fn host_this() -> Value {
    HOST_THIS.with(|slot| slot.borrow().clone())
}

/// `Promise.resolve(value)` for host code: a real promise (so `then`,
/// `catch`, and `finally` chain normally) fulfilled with `value`, or `value`
/// itself when it already is a promise. Reactions run as promise jobs.
pub fn resolved_promise(value: Value) -> Value {
    Value::Object(promise::promise_resolve(value))
}

/// `Promise.reject(reason)` for host code: a real promise rejected with
/// `reason`.
pub fn rejected_promise(reason: Value) -> Value {
    Value::Object(promise::promise_reject(reason))
}

/// The shared intrinsic prototype of the native error constructor `kind`
/// (`"Error"`, `"TypeError"`, `"RangeError"`, ...), so host code can build
/// error objects for which `instanceof TypeError` holds. Unknown names
/// return `Error.prototype`.
pub fn error_prototype(kind: &str) -> Object {
    errors::kind_prototype(kind)
}

/// Writes `target[key] = value` the way a script does; see
/// [`intrinsics::set_value_property`].
fn write_member(target: &Value, key: String, value: Value) -> JsResult<()> {
    intrinsics::set_value_property(target, key, value)
}

fn assign(scope: &ScopeRef, name: &str, value: Value) -> JsResult<()> {
    with_binding(scope, name, |binding| {
        if binding.value.is_none() {
            return Err(uninitialized(name));
        }
        if !binding.mutable {
            return Err(JsError::new(format!("Assignment to constant `{name}`")));
        }
        if let Some(setter) = &binding.setter {
            return setter(value);
        }
        binding.value = Some(value);
        Ok(())
    })
}

fn uninitialized(name: &str) -> JsError {
    JsError::new(format!("Cannot access `{name}` before initialization"))
}

fn already_declared(name: &str) -> JsError {
    JsError::new(format!("`{name}` has already been declared"))
}

/// Declares a `var`-style binding in exactly `scope`, keeping any existing
/// `var` binding of the same name.
fn declare_var(scope: &ScopeRef, name: &str) -> JsResult<()> {
    let mut scope = scope.lock_scope();
    match scope.bindings.get_mut(name) {
        Some(binding) if binding.lexical => Err(already_declared(name)),
        Some(binding) => {
            binding.host = false;
            Ok(())
        }
        None => {
            scope.bindings.insert(
                name.to_owned(),
                Binding {
                    value: Some(Value::Undefined),
                    mutable: true,
                    lexical: false,
                    host: false,
                    setter: None,
                },
            );
            Ok(())
        }
    }
}

/// Declares a block-scoped binding in exactly `scope`.
fn declare_lexical(
    scope: &ScopeRef,
    name: &str,
    mutable: bool,
    value: Option<Value>,
) -> JsResult<()> {
    let mut scope = scope.lock_scope();
    if scope.bindings.contains_key(name) {
        return Err(already_declared(name));
    }
    scope.bindings.insert(
        name.to_owned(),
        Binding {
            value,
            mutable,
            lexical: true,
            host: false,
            setter: None,
        },
    );
    Ok(())
}

/// Sets a binding that was hoisted into exactly `scope`.
fn initialize(scope: &ScopeRef, name: &str, value: Value) {
    if let Some(binding) = scope.lock_scope().bindings.get_mut(name) {
        binding.value = Some(value);
    }
}

/// A chain of lexical scopes used while executing a JavaScript program.
pub struct Environment {
    scope: ScopeRef,
}

impl Environment {
    /// Creates an environment with one empty global scope.
    pub fn new() -> Self {
        Self {
            scope: Arc::default(),
        }
    }

    /// Reads the nearest binding with `name`.
    ///
    /// Fails if no binding exists or if a `let`/`const` binding has not been
    /// initialized yet.
    pub fn get(&self, name: &str) -> JsResult<Value> {
        read(&self.scope, name)
    }

    /// Updates the nearest mutable binding with `name`, returning `value`.
    ///
    /// Fails for undeclared names, constants, and uninitialized bindings.
    pub fn set(&mut self, name: &str, value: Value) -> JsResult<Value> {
        assign(&self.scope, name, value.clone())?;
        Ok(value)
    }
}

impl Default for Environment {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Environment {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Environment")
            .finish_non_exhaustive()
    }
}

/// A callable JavaScript function value.
///
/// Cloning is cheap and preserves identity: clones compare equal with `==`
/// and `===`, while separately created functions never do.
#[derive(Clone)]
pub struct Function(Arc<FunctionKind>);

enum FunctionKind {
    Script {
        name: String,
        params: Vec<String>,
        body: Vec<Statement>,
        closure: ScopeRef,
        /// Ordinary expressions bind `this` even in legacy interpreter mode.
        ordinary_this: bool,
        /// Own properties, such as the `prototype` object of a constructor.
        properties: Object,
    },
    Host {
        name: String,
        function: HostFunction,
        constructor: Option<HostFunction>,
        /// Own properties such as a constructor's `prototype`.
        properties: Object,
        /// For functions made by `Function.prototype.bind`: the target, the
        /// bound `this`, and the bound leading arguments.
        bound: Option<Box<BoundFunction>>,
    },
    /// A function compiled to bytecode; only the VM can run it.
    Bytecode {
        template: Arc<FunctionTemplate>,
        captures: Arc<Vec<BytecodeCapture>>,
        lexical_this: Option<Value>,
        /// Own properties, such as a constructor's `prototype`.
        properties: Object,
        /// The prototype object that `super.name` is looked up from. It owns
        /// its methods, so the link back is weak.
        home_object: Option<WeakObject>,
        /// The parent class constructor of a derived class.
        parent: Option<Function>,
    },
}

impl Function {
    /// Creates a tree-walk script function. Every script function gets a
    /// fresh `prototype` object whose `constructor` refers back to it without
    /// keeping it alive, so `F.prototype.method = ...` and `new F()` work.
    fn script(
        name: String,
        params: Vec<String>,
        body: Vec<Statement>,
        closure: ScopeRef,
        ordinary_this: bool,
    ) -> Self {
        let function = Self(Arc::new(FunctionKind::Script {
            name,
            params,
            body,
            closure,
            ordinary_this,
            properties: Object::new(),
        }));
        let prototype = Object::new();
        prototype.set_constructor(&function);
        function.set_own("prototype", Value::Object(prototype));
        function.set_enumerable_own("prototype", false);
        function
    }

    /// Marks an own property of the function as enumerable or not.
    pub(crate) fn set_enumerable_own(&self, key: &str, enumerable: bool) {
        if let Some(table) = self.property_table() {
            table.set_enumerable(key, enumerable);
        }
    }
}

/// The parts of a bound function, which the VM unwraps so calling one runs
/// the target in the same VM.
pub(crate) struct BoundFunction {
    pub(crate) target: Function,
    pub(crate) this: Value,
    pub(crate) arguments: Vec<Value>,
}

impl Function {
    /// Wraps a Rust host function as a JavaScript function named `name`.
    pub fn from_host(name: impl Into<String>, function: HostFunction) -> Self {
        Self(Arc::new(FunctionKind::Host {
            name: name.into(),
            function,
            constructor: None,
            properties: Object::new(),
            bound: None,
        }))
    }

    /// Creates the result of `target.bind(this, ...arguments)`: calling it
    /// calls `target` with `this` and the bound arguments followed by the
    /// call's own arguments, and `new` constructs `target`.
    pub(crate) fn bound(target: Function, this: Value, arguments: Vec<Value>) -> Self {
        let name = format!("bound {}", target.name());
        let call = {
            let (target, this, arguments) = (target.clone(), this.clone(), arguments.clone());
            Arc::new(move |args: &[Value]| {
                let mut all = arguments.clone();
                all.extend_from_slice(args);
                intrinsics::call_function(&target, this.clone(), &all)
            }) as HostFunction
        };
        let construct = {
            let (target, arguments) = (target.clone(), arguments.clone());
            Arc::new(move |args: &[Value]| {
                let mut all = arguments.clone();
                all.extend_from_slice(args);
                target.construct(&all)
            }) as HostFunction
        };
        Self(Arc::new(FunctionKind::Host {
            name,
            function: call,
            constructor: Some(construct),
            properties: Object::new(),
            bound: Some(Box::new(BoundFunction {
                target,
                this,
                arguments,
            })),
        }))
    }

    /// The target, `this`, and leading arguments of a bound function.
    pub(crate) fn bound_parts(&self) -> Option<&BoundFunction> {
        match &*self.0 {
            FunctionKind::Host { bound, .. } => bound.as_deref(),
            _ => None,
        }
    }

    /// The number of declared parameters, the function's `length`.
    pub(crate) fn declared_length(&self) -> usize {
        match &*self.0 {
            FunctionKind::Script { params, .. } => params.len(),
            FunctionKind::Host {
                bound: Some(bound), ..
            } => bound
                .target
                .declared_length()
                .saturating_sub(bound.arguments.len()),
            FunctionKind::Host { .. } => 0,
            FunctionKind::Bytecode { template, .. } => usize::from(template.param_count),
        }
    }

    /// Wraps a Rust callback as a callable and constructible JavaScript
    /// function. The constructor callback receives the arguments passed to
    /// `new` and must return the constructed value.
    pub fn from_host_constructor(
        name: impl Into<String>,
        function: HostFunction,
        constructor: HostFunction,
    ) -> Self {
        Self(Arc::new(FunctionKind::Host {
            name: name.into(),
            function,
            constructor: Some(constructor),
            properties: Object::new(),
            bound: None,
        }))
    }

    /// The function's declared name.
    pub fn name(&self) -> &str {
        match &*self.0 {
            FunctionKind::Script { name, .. } | FunctionKind::Host { name, .. } => name,
            FunctionKind::Bytecode { template, .. } => &template.name,
        }
    }

    /// Creates a bytecode function with captured lexical bindings.
    pub(crate) fn from_template_with_captures(
        template: Arc<FunctionTemplate>,
        home_object: Option<Object>,
        parent: Option<Function>,
        prototype: Option<Object>,
        captures: Vec<BytecodeCapture>,
        lexical_this: Option<Value>,
    ) -> Self {
        let constructible = template.kind.is_constructor();
        let function = Self(Arc::new(FunctionKind::Bytecode {
            template,
            captures: Arc::new(captures),
            lexical_this,
            properties: Object::new(),
            home_object: home_object.as_ref().map(Object::downgrade),
            parent,
        }));
        if constructible {
            let prototype = prototype.unwrap_or_default();
            prototype.set_constructor(&function);
            function.set_own("prototype", Value::Object(prototype));
        }
        function
    }

    /// The compiled template, for bytecode functions.
    pub(crate) fn template(&self) -> Option<&Arc<FunctionTemplate>> {
        match &*self.0 {
            FunctionKind::Bytecode { template, .. } => Some(template),
            _ => None,
        }
    }

    pub(crate) fn captures(&self) -> Option<&Arc<Vec<BytecodeCapture>>> {
        match &*self.0 {
            FunctionKind::Bytecode { captures, .. } => Some(captures),
            _ => None,
        }
    }

    pub(crate) fn lexical_this(&self) -> Option<Value> {
        match &*self.0 {
            FunctionKind::Bytecode { lexical_this, .. } => lexical_this.clone(),
            _ => None,
        }
    }

    /// The prototype object `super.name` reads from, for bytecode methods.
    pub(crate) fn home_object(&self) -> Option<Object> {
        match &*self.0 {
            FunctionKind::Bytecode { home_object, .. } => {
                home_object.as_ref().and_then(WeakObject::upgrade)
            }
            _ => None,
        }
    }

    /// Returns a non-owning reference to this function.
    pub(crate) fn downgrade(&self) -> WeakFunction {
        WeakFunction(Arc::downgrade(&self.0))
    }

    /// The parent class constructor, for derived bytecode classes.
    pub(crate) fn parent(&self) -> Option<&Function> {
        match &*self.0 {
            FunctionKind::Bytecode { parent, .. } => parent.as_ref(),
            _ => None,
        }
    }

    /// Reads an own property of a host or bytecode function, running an own
    /// host getter when one is defined. A getter error reads as missing.
    pub(crate) fn get_own(&self, key: &str) -> Option<Value> {
        match &*self.0 {
            FunctionKind::Bytecode { properties, .. }
            | FunctionKind::Host { properties, .. }
            | FunctionKind::Script { properties, .. } => properties.get_own_or_accessor(key),
        }
    }

    /// Returns an own property of a function, such as a constructor's
    /// `prototype`.
    ///
    /// Every function kind has an own property table; script functions start
    /// with a `prototype` object.
    pub fn get_own_property(&self, key: &str) -> Option<Value> {
        self.get_own(key)
    }

    /// Sets an own property on a function. Returns `true`: every function
    /// kind has an own property table.
    pub fn set_own_property(&self, key: &str, value: Value) -> bool {
        self.set_own(key, value)
    }

    /// Defines a read-only own property on a function.
    ///
    /// The function retains the supplied value; cloning a value handle preserves
    /// its identity. Always returns `true`. Script assignment cannot replace the
    /// property.
    pub fn set_read_only_property(&self, key: &str, value: Value) -> bool {
        match &*self.0 {
            FunctionKind::Bytecode { properties, .. }
            | FunctionKind::Host { properties, .. }
            | FunctionKind::Script { properties, .. } => {
                properties.set_read_only(key, value);
                true
            }
        }
    }

    /// The own property table of a function, shared with the function.
    pub(crate) fn property_table(&self) -> Option<Object> {
        match &*self.0 {
            FunctionKind::Bytecode { properties, .. }
            | FunctionKind::Host { properties, .. }
            | FunctionKind::Script { properties, .. } => Some(properties.clone()),
        }
    }

    /// Returns whether this is a host (Rust) function that is not the result
    /// of `Function.prototype.bind`.
    pub fn is_unbound_host(&self) -> bool {
        matches!(&*self.0, FunctionKind::Host { bound: None, .. })
    }

    /// Returns whether this function was compiled for the bytecode VM.
    pub fn is_bytecode_function(&self) -> bool {
        self.template().is_some()
    }

    /// Constructs an instance by applying `new` to this function.
    ///
    /// Host functions use their constructor callback and fail if they have
    /// none. Bytecode functions run in a fresh VM that keeps the current
    /// realm's globals when called from inside a realm evaluation. Tree-walk
    /// functions run in a fresh interpreter with a new object inheriting from
    /// their `prototype` property as `this`.
    pub fn construct(&self, arguments: &[Value]) -> JsResult<Value> {
        match &*self.0 {
            FunctionKind::Host {
                constructor: Some(constructor),
                ..
            } => constructor(arguments),
            FunctionKind::Host { .. } => Err(JsError::runtime("function is not a constructor")),
            FunctionKind::Script { .. } => with_engine_stack(|| {
                Interpreter::new(ExecutionLimits::default()).construct(self, arguments)
            }),
            // The VM only hands bytecode functions back to this method's
            // callers, so this cannot recurse into another `construct`.
            FunctionKind::Bytecode { .. } => crate::Vm::construct_function(self.clone(), arguments),
        }
    }

    /// Calls this function with an explicit receiver using a fresh bytecode
    /// VM. Host and tree-walk functions use their existing call mechanism.
    pub fn call_with_this(&self, receiver: Value, arguments: &[Value]) -> JsResult<Value> {
        if self.template().is_some() {
            crate::Vm::call_function(self.clone(), receiver, arguments)
        } else if let Some(result) = self.call_host(&receiver, arguments) {
            result
        } else {
            with_engine_stack(|| {
                let mut interpreter = Interpreter::new(ExecutionLimits::default());
                interpreter.this_enabled = true;
                interpreter.call_with_this(self, receiver, arguments)
            })
        }
    }

    /// Writes an own property. Every function kind has a property table, so
    /// this returns `true`.
    pub(crate) fn set_own(&self, key: &str, value: Value) -> bool {
        match &*self.0 {
            FunctionKind::Bytecode { properties, .. }
            | FunctionKind::Host { properties, .. }
            | FunctionKind::Script { properties, .. } => {
                properties.set(key, value);
                true
            }
        }
    }

    pub(crate) fn define_script_accessor(
        &self,
        key: String,
        getter: Option<Function>,
        setter: Option<Function>,
    ) -> bool {
        match &*self.0 {
            FunctionKind::Bytecode { properties, .. }
            | FunctionKind::Host { properties, .. }
            | FunctionKind::Script { properties, .. } => {
                properties.define_script_accessor(key, getter, setter);
                true
            }
        }
    }

    pub(crate) fn script_getter(&self, key: &str) -> Option<Function> {
        match &*self.0 {
            FunctionKind::Bytecode { properties, .. }
            | FunctionKind::Host { properties, .. }
            | FunctionKind::Script { properties, .. } => properties.script_getter(key),
        }
    }

    pub(crate) fn script_setter(&self, key: &str) -> Option<Function> {
        match &*self.0 {
            FunctionKind::Bytecode { properties, .. }
            | FunctionKind::Host { properties, .. }
            | FunctionKind::Script { properties, .. } => properties.script_setter(key),
        }
    }

    /// Calls a host function with `receiver` as `this`. Returns `None` for any
    /// other kind.
    pub(crate) fn call_host(
        &self,
        receiver: &Value,
        arguments: &[Value],
    ) -> Option<JsResult<Value>> {
        match &*self.0 {
            FunctionKind::Host { function, .. } => {
                Some(with_host_this(receiver.clone(), || function(arguments)))
            }
            _ => None,
        }
    }

    /// Invokes this function with `arguments`.
    ///
    /// Script functions execute with their captured lexical environment, and
    /// host functions receive the supplied values directly. This is used by
    /// host APIs that need to call a JavaScript callback, such as DOM events.
    /// Bytecode functions are not run here; the VM executes those.
    pub fn call(&self, arguments: &[Value]) -> JsResult<Value> {
        with_engine_stack(|| Interpreter::new(ExecutionLimits::default()).call(self, arguments))
    }
}

/// A non-owning reference to a [`Function`], used to break reference cycles.
#[derive(Clone)]
pub(crate) struct WeakFunction(std::sync::Weak<FunctionKind>);

impl WeakFunction {
    /// Returns the function if something else still keeps it alive.
    pub(crate) fn upgrade(&self) -> Option<Function> {
        self.0.upgrade().map(Function)
    }
}

impl PartialEq for Function {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for Function {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Function({})", self.name())
    }
}

/// The JavaScript string form of the function. Source text is not retained,
/// so script functions show their signature with a placeholder body.
impl fmt::Display for Function {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &*self.0 {
            FunctionKind::Script { name, params, .. } => {
                write!(
                    formatter,
                    "function {name}({}) {{ [code] }}",
                    params.join(", ")
                )
            }
            FunctionKind::Host { name, .. } => {
                write!(formatter, "function {name}() {{ [native code] }}")
            }
            FunctionKind::Bytecode { template, .. } if template.kind.is_class() => {
                write!(formatter, "class {} {{ [code] }}", template.name)
            }
            FunctionKind::Bytecode { template, .. } => {
                write!(formatter, "function {}() {{ [code] }}", template.name)
            }
        }
    }
}

/// Evaluates a parsed program with a fresh environment, returning its
/// completion value (the value of the last value-producing statement).
///
/// Runs on the engine thread described in the module documentation and
/// stops after [`DEFAULT_STEP_LIMIT`] steps.
pub fn evaluate_program(program: &Program) -> JsResult<Value> {
    evaluate_program_with_limits(program, ExecutionLimits::default())
}

/// Evaluates a program like [`evaluate_program`], but fails with a
/// step-limit error once `step_limit` statements and expressions have been
/// evaluated. A limit of `0` rejects every non-empty program.
pub fn evaluate_program_with_step_limit(program: &Program, step_limit: u64) -> JsResult<Value> {
    evaluate_program_with_limits(
        program,
        ExecutionLimits {
            step_limit,
            ..ExecutionLimits::default()
        },
    )
}

/// Evaluates a program with caller-provided resource limits, in a fresh
/// global state that is discarded afterwards.
pub fn evaluate_program_with_limits(program: &Program, limits: ExecutionLimits) -> JsResult<Value> {
    GlobalState::new().evaluate(program, limits)
}

/// The persistent global environment of one realm.
///
/// Globals live in two layers so scripts can be evaluated repeatedly:
/// `object` holds host globals plus `var` and function declarations, and
/// `lexical` (a child of `object`) holds top-level `let` and `const`. Lookups
/// check `lexical` first, so a `let` shadows a host global of the same name.
#[derive(Clone)]
pub(crate) struct GlobalState {
    object: ScopeRef,
    lexical: ScopeRef,
}

impl GlobalState {
    /// Creates an empty global state with no host or script bindings.
    pub(crate) fn new() -> Self {
        let object: ScopeRef = Arc::default();
        let lexical = child_scope(&object);
        let state = Self { object, lexical };
        builtins::install(&state);
        global_functions::install(&state);
        state
    }

    /// Binds a host-provided global, replacing any binding in the object
    /// layer. A script `let`/`const` of the same name still shadows it.
    ///
    /// Installing an object as `globalThis` makes it the global object (for
    /// example a browser's `window`): every existing global binding it does
    /// not already have becomes one of its properties, and later host
    /// globals are mirrored onto it.
    pub(crate) fn install_host(&self, name: &str, value: Value) {
        if name == "globalThis"
            && let Value::Object(global) = &value
        {
            let values = self
                .object
                .lock_scope()
                .bindings
                .iter()
                .filter(|(name, _)| name.as_str() != "globalThis")
                .filter_map(|(name, binding)| {
                    binding.value.clone().map(|value| (name.clone(), value))
                })
                .collect::<Vec<_>>();
            for (name, value) in values {
                if !global.contains_key(&name) {
                    global.set(name, value);
                }
            }
            global.set("globalThis", value.clone());
        }
        let (previous, global_this) = {
            let mut scope = self.object.lock_scope();
            let previous = scope.bindings.insert(
                name.to_owned(),
                Binding {
                    value: Some(value.clone()),
                    mutable: true,
                    lexical: false,
                    host: true,
                    setter: None,
                },
            );
            let previous = previous.and_then(|binding| binding.value);
            let global_this = (name != "globalThis")
                .then(|| {
                    scope
                        .bindings
                        .get("globalThis")
                        .and_then(|binding| binding.value.clone())
                })
                .flatten();
            (previous, global_this)
        };
        // Mirror as a plain data property, replacing only a value this
        // binding mirrored before. A property the host put on the global
        // object itself (such as a window's `location` accessor) keeps
        // control of its value, and no setter runs.
        if let Some(Value::Object(global)) = global_this
            && (!global.contains_key(name)
                || (previous.is_some() && global.get_own(name) == previous))
        {
            global.set(name.to_owned(), value);
        }
    }

    pub(crate) fn install_global_this(&self) {
        let global = Object::new();
        let values = self
            .object
            .lock_scope()
            .bindings
            .iter()
            .filter_map(|(name, binding)| binding.value.clone().map(|value| (name.clone(), value)))
            .collect::<Vec<_>>();
        for (name, value) in values {
            let _ = global.set_property(name, value);
        }
        let value = Value::Object(global.clone());
        let _ = global.set_property("globalThis", value.clone());
        self.install_host("globalThis", value);
    }

    /// Sets the host hook that handles assignment to a registered global.
    pub(crate) fn set_host_setter(&self, name: &str, setter: HostSetter) -> JsResult<()> {
        let mut object = self.object.lock_scope();
        let binding = object
            .bindings
            .get_mut(name)
            .ok_or_else(|| JsError::new(format!("host global `{name}` is not registered")))?;
        if !binding.host {
            return Err(JsError::new(format!("`{name}` is not a host global")));
        }
        binding.setter = Some(setter);
        Ok(())
    }

    /// Declares a global binding emitted by the bytecode compiler.
    pub(crate) fn bytecode_declare(&self, name: &str, kind: VarKind) -> JsResult<()> {
        match kind {
            VarKind::Var => {
                if self.lexical.lock_scope().bindings.contains_key(name) {
                    return Err(already_declared(name));
                }
                declare_var(&self.object, name)
            }
            VarKind::Let | VarKind::Const => {
                let lexical = self.lexical.lock_scope();
                let object = self.object.lock_scope();
                if lexical.bindings.contains_key(name)
                    || object
                        .bindings
                        .get(name)
                        .is_some_and(|binding| !binding.host)
                {
                    return Err(already_declared(name));
                }
                drop(object);
                drop(lexical);
                declare_lexical(&self.lexical, name, kind == VarKind::Let, None)
            }
        }
    }

    /// Probe-then-apply Global Declaration Instantiation for a bytecode chunk.
    ///
    /// Every conflict is checked before any binding is created, so a
    /// redeclaration error leaves existing Realm globals untouched.
    pub(crate) fn instantiate_bytecode_bindings(
        &self,
        bindings: &[(String, VarKind)],
    ) -> JsResult<()> {
        let mut var_names: Vec<&str> = Vec::new();
        let mut lexical: Vec<(&str, VarKind)> = Vec::new();
        for (name, kind) in bindings {
            match kind {
                VarKind::Var => var_names.push(name.as_str()),
                VarKind::Let | VarKind::Const => lexical.push((name.as_str(), *kind)),
            }
        }

        {
            let lexical_scope = self.lexical.lock_scope();
            let object = self.object.lock_scope();
            for (index, (name, _)) in lexical.iter().enumerate() {
                let conflicts = lexical[..index].iter().any(|(other, _)| other == name)
                    || var_names.iter().any(|var| var == name)
                    || lexical_scope.bindings.contains_key(*name)
                    || object
                        .bindings
                        .get(*name)
                        .is_some_and(|binding| !binding.host);
                if conflicts {
                    return Err(already_declared(name));
                }
            }
            if let Some(name) = var_names
                .iter()
                .find(|name| lexical_scope.bindings.contains_key(**name))
            {
                return Err(already_declared(name));
            }
        }

        for name in &var_names {
            self.bytecode_declare(name, VarKind::Var)?;
        }
        for (name, kind) in lexical {
            self.bytecode_declare(name, kind)?;
        }
        Ok(())
    }

    /// Returns the global object: the object currently bound as the host
    /// global `globalThis`, if any.
    pub(crate) fn global_object(&self) -> Option<Object> {
        match self
            .object
            .lock_scope()
            .bindings
            .get("globalThis")
            .and_then(|binding| binding.value.clone())
        {
            Some(Value::Object(global)) => Some(global),
            _ => None,
        }
    }

    /// The `this` value of top-level script code and of sloppy-mode functions
    /// called without a receiver: the global object, or `undefined` when
    /// there is none.
    pub(crate) fn global_this(&self) -> Value {
        self.global_object().map_or(Value::Undefined, Value::Object)
    }

    /// Whether `name` is a binding of the object layer declared by a script
    /// (`var` or function), which is mirrored onto the global object.
    fn is_script_var(&self, name: &str) -> bool {
        self.object
            .lock_scope()
            .bindings
            .get(name)
            .is_some_and(|binding| !binding.host)
    }

    /// Copies a script `var` or function binding's new value onto the global
    /// object, so `window.name` reads it. Read-only or rejecting host
    /// properties keep their value.
    fn mirror_var(&self, name: &str, value: &Value) {
        if self.is_script_var(name)
            && let Some(global) = self.global_object()
        {
            let _ = global.set_property(name.to_owned(), value.clone());
        }
    }

    /// Reads a global property of the global object for a name that has no
    /// binding, such as one a script created with `window.name = value`.
    fn global_property(&self, name: &str) -> JsResult<Option<Value>> {
        match self.global_object() {
            Some(global) => global.get_property(name),
            None => Ok(None),
        }
    }

    /// Reads a global binding for bytecode, including host-provided globals
    /// and properties of the global object.
    pub(crate) fn bytecode_load(&self, name: &str) -> JsResult<Value> {
        if self.lexical.lock_scope().bindings.contains_key(name) {
            read(&self.lexical, name)
        } else if self.object.lock_scope().bindings.contains_key(name) {
            read(&self.object, name)
        } else if let Some(value) = self.global_property(name)? {
            Ok(value)
        } else {
            read(&self.object, name)
        }
    }

    /// Returns whether a global binding exists, including an uninitialized
    /// lexical binding in its temporal dead zone, or the global object has a
    /// property named `name`.
    pub(crate) fn bytecode_has(&self, name: &str) -> bool {
        self.lexical.lock_scope().bindings.contains_key(name)
            || self.object.lock_scope().bindings.contains_key(name)
            || self.global_property(name).ok().flatten().is_some()
    }

    /// Initializes a global binding for bytecode.
    pub(crate) fn bytecode_initialize(&self, name: &str, value: Value) -> JsResult<()> {
        if self.lexical.lock_scope().bindings.contains_key(name) {
            initialize(&self.lexical, name, value);
            Ok(())
        } else if self.object.lock_scope().bindings.contains_key(name) {
            self.mirror_var(name, &value);
            initialize(&self.object, name, value);
            Ok(())
        } else {
            Err(JsError::runtime(format!(
                "global binding `{name}` is unavailable"
            )))
        }
    }

    /// Assigns a global binding for bytecode, honoring host setters.
    ///
    /// A name with no binding updates the global object's property of that
    /// name when it has one (for example one created by
    /// `window.name = value`). Assigning a name that is neither declared nor
    /// a global-object property is an error: sloppy-mode implicit globals
    /// are not created.
    pub(crate) fn bytecode_store(&self, name: &str, value: Value) -> JsResult<Value> {
        if self.lexical.lock_scope().bindings.contains_key(name) {
            assign(&self.lexical, name, value.clone())?;
        } else if self.object.lock_scope().bindings.contains_key(name) {
            assign(&self.object, name, value.clone())?;
            self.mirror_var(name, &value);
        } else if let Some(global) = self.global_object()
            && global.get_property(name)?.is_some()
        {
            global.set_property(name.to_owned(), value.clone())?;
        } else {
            assign(&self.object, name, value.clone())?;
        }
        Ok(value)
    }

    /// Returns the registered host-global name referring to `value`.
    pub(crate) fn host_global_name(&self, value: &Value) -> Option<String> {
        self.object
            .lock_scope()
            .bindings
            .iter()
            .find(|(_, binding)| binding.host && binding.value.as_ref() == Some(value))
            .map(|(name, _)| name.clone())
    }

    /// Finds a global name currently referring to `value`, for call errors.
    pub(crate) fn bytecode_name_for_value(&self, value: &Value) -> Option<String> {
        let lexical = self.lexical.lock_scope();
        if let Some((name, _)) = lexical
            .bindings
            .iter()
            .find(|(_, binding)| binding.value.as_ref() == Some(value))
        {
            return Some(name.clone());
        }
        let object = self.object.lock_scope();
        object
            .bindings
            .iter()
            .find(|(_, binding)| binding.value.as_ref() == Some(value))
            .map(|(name, _)| name.clone())
    }

    /// Evaluates `program` against the persistent globals.
    ///
    /// Declarations are validated before any is applied, so a redeclaration
    /// error leaves the globals untouched. Errors thrown while running keep
    /// the effects that happened before them, as in JavaScript.
    pub(crate) fn evaluate(&self, program: &Program, limits: ExecutionLimits) -> JsResult<Value> {
        self.evaluate_with_this_enabled(program, limits, Value::Undefined, false)
    }

    /// Evaluates `program` with a host-specified global `this` value.
    pub(crate) fn evaluate_with_this(
        &self,
        program: &Program,
        limits: ExecutionLimits,
        this_value: Value,
    ) -> JsResult<Value> {
        self.evaluate_with_this_enabled(program, limits, this_value, true)
    }

    fn evaluate_with_this_enabled(
        &self,
        program: &Program,
        limits: ExecutionLimits,
        this_value: Value,
        this_enabled: bool,
    ) -> JsResult<Value> {
        log::trace!("evaluating {} top-level statements", program.body.len());
        let globals = self.clone();
        with_engine_stack(|| {
            intrinsics::with_globals(Some(globals), || {
                self.evaluate_on_engine_thread(program, limits, this_value, this_enabled)
            })
        })
    }

    fn evaluate_on_engine_thread(
        &self,
        program: &Program,
        limits: ExecutionLimits,
        this_value: Value,
        this_enabled: bool,
    ) -> JsResult<Value> {
        {
            self.declare_globals(&program.body)?;
            let mut interpreter = Interpreter::new(limits);
            interpreter.this_value = this_value;
            interpreter.this_enabled = this_enabled;
            let completion = interpreter.execute_statements(&self.lexical, &program.body)?;
            Ok(match completion {
                Completion::Normal(value) => value.unwrap_or(Value::Undefined),
                Completion::Return(value) => value,
                Completion::Break | Completion::Continue => Value::Undefined,
            })
        }
    }

    /// Global declaration instantiation: checks every conflict first, then
    /// hoists `var`s, functions, and uninitialized `let`/`const` bindings.
    fn declare_globals(&self, statements: &[Statement]) -> JsResult<()> {
        let probe: ScopeRef = Arc::default();
        hoist_var_declarations(&probe, statements)?;
        let mut var_names: Vec<String> = probe.lock_scope().bindings.keys().cloned().collect();
        let mut lexical_names: Vec<&str> = Vec::new();
        for statement in statements.iter().flat_map(Statement::declaration_entries) {
            match statement {
                Statement::FunctionDeclaration { name, .. } => var_names.push(name.clone()),
                Statement::VariableDeclaration {
                    kind: VarKind::Let | VarKind::Const,
                    name,
                    ..
                } => lexical_names.push(name),
                _ => {}
            }
        }

        {
            let lexical = self.lexical.lock_scope();
            let object = self.object.lock_scope();
            for (index, name) in lexical_names.iter().enumerate() {
                let conflicts = lexical_names[..index].contains(name)
                    || var_names.iter().any(|var| var == name)
                    || lexical.bindings.contains_key(*name)
                    || object
                        .bindings
                        .get(*name)
                        .is_some_and(|binding| !binding.host);
                if conflicts {
                    return Err(already_declared(name));
                }
            }
            if let Some(name) = var_names
                .iter()
                .find(|name| lexical.bindings.contains_key(name.as_str()))
            {
                return Err(already_declared(name));
            }
        }

        for name in &var_names {
            declare_var(&self.object, name)?;
        }
        for statement in statements.iter().flat_map(Statement::declaration_entries) {
            match statement {
                Statement::VariableDeclaration {
                    kind: kind @ (VarKind::Let | VarKind::Const),
                    name,
                    ..
                } => declare_lexical(&self.lexical, name, *kind == VarKind::Let, None)?,
                Statement::FunctionDeclaration {
                    name, params, body, ..
                } => {
                    let function = Value::Function(Function::script(
                        name.clone(),
                        params.clone(),
                        body.clone(),
                        Arc::clone(&self.lexical),
                        false,
                    ));
                    initialize(&self.object, name, function);
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// Evaluates one expression in a fresh, empty environment.
///
/// Runs on the engine thread described in the module documentation and
/// stops after [`DEFAULT_STEP_LIMIT`] steps.
pub fn evaluate(expression: &Expr) -> JsResult<Value> {
    with_engine_stack(|| {
        Interpreter::new(ExecutionLimits::default()).evaluate(expression, &Arc::default())
    })
}

/// Statement result; `Normal(None)` is an empty completion, such as from a
/// declaration, which does not replace the previous completion value.
enum Completion {
    Normal(Option<Value>),
    Return(Value),
    /// `break` on its way to the innermost loop.
    Break,
    /// `continue` on its way to the innermost loop.
    Continue,
}

struct Interpreter {
    stack: StackGuard,
    steps_remaining: u64,
    call_depth: u64,
    loop_iterations_remaining: u64,
    call_depth_limit: u64,
    this_value: Value,
    this_enabled: bool,
}

impl Interpreter {
    /// Creates an interpreter measuring stack use from the caller's frame and
    /// allowing `step_limit` evaluation steps.
    fn new(limits: ExecutionLimits) -> Self {
        Self {
            stack: StackGuard::new(),
            steps_remaining: limits.step_limit,
            call_depth: 0,
            loop_iterations_remaining: limits.loop_iteration_limit,
            call_depth_limit: limits.call_depth_limit,
            this_value: Value::Undefined,
            this_enabled: false,
        }
    }

    /// Charges one step and checks stack use before evaluating a statement or
    /// expression.
    fn guarded<T>(&mut self, action: impl FnOnce(&mut Self) -> JsResult<T>) -> JsResult<T> {
        if self.steps_remaining == 0 {
            log::warn!("evaluation step limit reached in the tree-walk interpreter");
            return Err(JsError::with_context(
                crate::JsErrorCategory::Limit,
                STEP_LIMIT_EXCEEDED,
                "evaluation step budget",
            ));
        }
        self.steps_remaining -= 1;
        if self.stack.exhausted() {
            log::warn!("native stack budget exhausted in the tree-walk interpreter");
            return Err(JsError::with_context(
                crate::JsErrorCategory::Limit,
                STACK_OVERFLOW,
                "call stack",
            ));
        }
        action(self)
    }

    fn next_loop_iteration(&mut self) -> JsResult<()> {
        if self.loop_iterations_remaining == 0 {
            log::warn!("loop iteration limit reached in the tree-walk interpreter");
            return Err(JsError::with_context(
                crate::JsErrorCategory::Limit,
                "Script exceeded the loop iteration limit",
                "while loop iteration",
            ));
        }
        self.loop_iterations_remaining -= 1;
        Ok(())
    }

    /// Runs a script or function body after hoisting its declarations.
    fn run_body(&mut self, scope: &ScopeRef, statements: &[Statement]) -> JsResult<Completion> {
        hoist_var_declarations(scope, statements)?;
        hoist_lexical_declarations(scope, statements, true)?;
        self.execute_statements(scope, statements)
    }

    fn execute_statements(
        &mut self,
        scope: &ScopeRef,
        statements: &[Statement],
    ) -> JsResult<Completion> {
        let mut value = None;
        for statement in statements.iter().flat_map(Statement::declaration_entries) {
            match self.execute_statement(scope, statement)? {
                Completion::Normal(Some(result)) => value = Some(result),
                Completion::Normal(None) => {}
                completion => return Ok(completion),
            }
        }
        Ok(Completion::Normal(value))
    }

    fn execute_statement(
        &mut self,
        scope: &ScopeRef,
        statement: &Statement,
    ) -> JsResult<Completion> {
        self.guarded(|interpreter| interpreter.execute_statement_unguarded(scope, statement))
    }

    fn execute_statement_unguarded(
        &mut self,
        scope: &ScopeRef,
        statement: &Statement,
    ) -> JsResult<Completion> {
        match statement {
            Statement::Empty => Ok(Completion::Normal(None)),
            Statement::DestructuringDeclaration { .. } => {
                Err(unsupported_here("destructuring declarations"))
            }
            Statement::Expression(expression) => {
                Ok(Completion::Normal(Some(self.evaluate(expression, scope)?)))
            }
            Statement::VariableDeclaration { kind, name, init } => {
                let value = match init {
                    Some(expression) => Some(self.evaluate(expression, scope)?),
                    None => None,
                };
                match (kind, value) {
                    (VarKind::Var, Some(value)) => assign(scope, name, value)?,
                    (VarKind::Var, None) => {}
                    (VarKind::Let | VarKind::Const, value) => {
                        initialize(scope, name, value.unwrap_or(Value::Undefined));
                    }
                }
                Ok(Completion::Normal(None))
            }
            Statement::VariableDeclarationList(statements) => {
                self.execute_statements(scope, statements)
            }
            Statement::Block(statements) => {
                let block_scope = child_scope(scope);
                hoist_lexical_declarations(&block_scope, statements, false)?;
                self.execute_statements(&block_scope, statements)
            }
            Statement::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let branch = if is_truthy(&self.evaluate(condition, scope)?) {
                    Some(then_branch)
                } else {
                    else_branch.as_ref()
                };
                let completion = match branch {
                    Some(branch) => self.execute_statement(scope, branch)?,
                    None => Completion::Normal(None),
                };
                Ok(match completion {
                    Completion::Normal(value) => {
                        Completion::Normal(Some(value.unwrap_or(Value::Undefined)))
                    }
                    completion => completion,
                })
            }
            Statement::While { condition, body } => {
                let mut last = Value::Undefined;
                while is_truthy(&self.evaluate(condition, scope)?) {
                    self.next_loop_iteration()?;
                    match self.execute_statement(scope, body)? {
                        Completion::Normal(Some(value)) => last = value,
                        Completion::Normal(None) | Completion::Continue => {}
                        Completion::Break => break,
                        completion @ Completion::Return(_) => return Ok(completion),
                    }
                }
                Ok(Completion::Normal(Some(last)))
            }
            Statement::For {
                init,
                condition,
                update,
                body,
            } => self.execute_for_statement(scope, init, condition, update, body),
            // Bound when the enclosing body or block was entered.
            Statement::FunctionDeclaration { .. } => Ok(Completion::Normal(None)),
            Statement::ClassDeclaration(_) => Err(unsupported_here("class declarations")),
            Statement::Return(expression) => Ok(Completion::Return(match expression {
                Some(expression) => self.evaluate(expression, scope)?,
                None => Value::Undefined,
            })),
            Statement::Throw(expression) => {
                let value = self.evaluate(expression, scope)?;
                Err(JsError::rethrown(value))
            }
            Statement::Break(_) => Ok(Completion::Break),
            Statement::Continue(_) => Ok(Completion::Continue),
            Statement::Try {
                block,
                handler,
                finalizer,
            } => self.execute_try(scope, block, handler.as_ref(), finalizer.as_deref()),
            Statement::DoWhile { .. }
            | Statement::ForOf { .. }
            | Statement::ForIn { .. }
            | Statement::Switch { .. }
            | Statement::Labeled { .. } => {
                Err(unsupported_here("additional control-flow statements"))
            }
        }
    }

    fn execute_for_statement(
        &mut self,
        scope: &ScopeRef,
        init: &Option<Box<Statement>>,
        condition: &Option<Expr>,
        update: &Option<Expr>,
        body: &Statement,
    ) -> JsResult<Completion> {
        let loop_scope = match init
            .as_deref()
            .and_then(|init| init.declaration_entries().first())
        {
            Some(Statement::VariableDeclaration {
                kind: VarKind::Let | VarKind::Const,
                ..
            }) => child_scope(scope),
            _ => Arc::clone(scope),
        };
        if let Some(init) = init {
            if !Arc::ptr_eq(&loop_scope, scope) {
                hoist_lexical_declarations(&loop_scope, std::slice::from_ref(init), false)?;
            }
            self.execute_statement(&loop_scope, init)?;
        }
        let mut last = Value::Undefined;
        while condition
            .as_ref()
            .map(|condition| {
                self.evaluate(condition, &loop_scope)
                    .map(|value| is_truthy(&value))
            })
            .transpose()?
            .unwrap_or(true)
        {
            self.next_loop_iteration()?;
            match self.execute_statement(&loop_scope, body)? {
                Completion::Normal(Some(value)) => last = value,
                Completion::Normal(None) | Completion::Continue => {}
                Completion::Break => break,
                completion @ Completion::Return(_) => return Ok(completion),
            }
            if let Some(update) = update {
                self.evaluate(update, &loop_scope)?;
            }
        }
        Ok(Completion::Normal(Some(last)))
    }

    /// Runs a block in its own lexical scope.
    fn execute_block(
        &mut self,
        scope: &ScopeRef,
        statements: &[Statement],
    ) -> JsResult<Completion> {
        let block_scope = child_scope(scope);
        hoist_lexical_declarations(&block_scope, statements, false)?;
        self.execute_statements(&block_scope, statements)
    }

    /// Runs `try`, `catch`, and `finally` with the same semantics as the
    /// bytecode VM: a catchable error from the `try` block goes to `catch`;
    /// `finally` then runs on every exit, and completing abruptly (an error,
    /// `return`, `break`, or `continue`) replaces the pending outcome. Limit
    /// errors skip both clauses because they end the script.
    fn execute_try(
        &mut self,
        scope: &ScopeRef,
        block: &[Statement],
        handler: Option<&crate::ast::CatchClause>,
        finalizer: Option<&[Statement]>,
    ) -> JsResult<Completion> {
        let mut outcome = self.execute_block(scope, block);
        if let (Some(clause), Err(error)) = (handler, &outcome)
            && error.category.is_catchable()
        {
            let caught = error.clone().into_caught_value();
            let catch_scope = child_scope(scope);
            if let Some(param) = &clause.param {
                catch_scope.lock_scope().bindings.insert(
                    param.clone(),
                    Binding {
                        value: Some(caught),
                        mutable: true,
                        lexical: true,
                        host: false,
                        setter: None,
                    },
                );
            }
            outcome = self.execute_block(&catch_scope, &clause.body);
        }
        if let Some(statements) = finalizer {
            if matches!(&outcome, Err(error) if !error.category.is_catchable()) {
                return outcome;
            }
            match self.execute_block(scope, statements)? {
                Completion::Normal(_) => {}
                abrupt => return Ok(abrupt),
            }
        }
        outcome.map(|completion| match completion {
            Completion::Normal(value) => {
                Completion::Normal(Some(value.unwrap_or(Value::Undefined)))
            }
            abrupt => abrupt,
        })
    }

    fn evaluate(&mut self, expression: &Expr, scope: &ScopeRef) -> JsResult<Value> {
        self.guarded(|interpreter| interpreter.evaluate_unguarded(expression, scope))
    }

    fn evaluate_unguarded(&mut self, expression: &Expr, scope: &ScopeRef) -> JsResult<Value> {
        match expression {
            Expr::Class(_) => Err(unsupported_here("class expressions")),
            // Methods never receive `this` in this evaluator, so it reads like
            // any other undeclared name.
            Expr::This if self.this_enabled => Ok(self.this_value.clone()),
            Expr::This => Err(JsError::new("`this` is not defined")),
            Expr::New {
                callee, arguments, ..
            } => {
                let constructor = self.evaluate(callee, scope)?;
                let Value::Function(function) = constructor else {
                    return Err(JsError::with_context(
                        crate::JsErrorCategory::Runtime,
                        format!("`{constructor}` is not a constructor"),
                        "new expression",
                    ));
                };
                let arguments = arguments
                    .iter()
                    .map(|argument| self.evaluate(argument, scope))
                    .collect::<JsResult<Vec<_>>>()?;
                self.construct(&function, &arguments)
            }
            Expr::SuperCall { .. } | Expr::SuperMember { .. } => Err(unsupported_here("`super`")),
            Expr::Identifier(name) => read(scope, name),
            Expr::FunctionExpression {
                name,
                params,
                body,
                flags,
            } => {
                if flags.is_coroutine() {
                    return Err(unsupported_here("async functions and generators"));
                }
                let closure = if name.is_some() {
                    child_scope(scope)
                } else {
                    Arc::clone(scope)
                };
                let function = Value::Function(Function::script(
                    name.clone().unwrap_or_default(),
                    params.clone(),
                    body.clone(),
                    Arc::clone(&closure),
                    true,
                ));
                if let Some(name) = name {
                    declare_lexical(&closure, name, false, None)?;
                    initialize(&closure, name, function.clone());
                }
                Ok(function)
            }
            Expr::ArrowFunction {
                params,
                body,
                flags,
            } => {
                if flags.is_coroutine() {
                    return Err(unsupported_here("async functions"));
                }
                let body = match body {
                    ArrowBody::Expression(expression) => {
                        vec![Statement::Return(Some((**expression).clone()))]
                    }
                    ArrowBody::Block(statements) => statements.clone(),
                };
                Ok(Value::Function(Function::script(
                    String::new(),
                    params.clone(),
                    body,
                    Arc::clone(scope),
                    false,
                )))
            }
            Expr::Assign { name, value } => {
                let value = self.evaluate(value, scope)?;
                assign(scope, name, value.clone())?;
                Ok(value)
            }
            Expr::Number(number) => Ok(Value::Number(*number)),
            Expr::String(text) => Ok(Value::String(text.clone())),
            Expr::RegExp { pattern, flags } => regexp::create(pattern, flags).map(Value::Object),
            Expr::Boolean(value) => Ok(Value::Boolean(*value)),
            Expr::Null => Ok(Value::Null),
            Expr::Undefined => Ok(Value::Undefined),
            Expr::Unary { operator, operand } => {
                // `typeof missing` is `"undefined"`, not a reference error.
                if *operator == UnaryOperator::Typeof
                    && let Expr::Identifier(name) = &**operand
                    && !is_declared(scope, name)
                {
                    return Ok(Value::String("undefined".to_owned()));
                }
                let value = self.evaluate(operand, scope)?;
                Ok(unary(*operator, &value))
            }
            Expr::Binary {
                left,
                operator,
                right,
            } => {
                let left = self.evaluate(left, scope)?;
                let right = self.evaluate(right, scope)?;
                binary(*operator, &left, &right)
            }
            Expr::Logical {
                left,
                operator,
                right,
            } => {
                let left = self.evaluate(left, scope)?;
                let use_right = match operator {
                    LogicalOperator::And => is_truthy(&left),
                    LogicalOperator::Or => !is_truthy(&left),
                    LogicalOperator::Nullish => is_nullish(&left),
                };
                if use_right {
                    self.evaluate(right, scope)
                } else {
                    Ok(left)
                }
            }
            Expr::Call {
                callee, arguments, ..
            } => {
                let (function, receiver) = self.evaluate_callee(callee, scope)?;
                let arguments = self.evaluate_arguments(arguments, scope)?;
                self.call_value_with_this(function, callee, receiver, &arguments)
            }
            Expr::Member {
                object, property, ..
            } => {
                let target = self.evaluate(object, scope)?;
                let key = self.property_key(property, scope)?;
                read_member(&target, &key)
            }
            Expr::MemberAssign {
                object,
                property,
                value,
            } => {
                let target = self.evaluate(object, scope)?;
                let key = self.property_key(property, scope)?;
                let value = self.evaluate(value, scope)?;
                write_member(&target, key, value.clone())?;
                Ok(value)
            }
            Expr::Object(properties) => {
                let object = Object::new();
                for property in properties {
                    if property.kind != crate::ast::ObjectPropertyKind::Value {
                        return Err(unsupported_here("object literal accessors"));
                    }
                    let key = match &property.key {
                        PropertyKey::Named(name) => name.clone(),
                        PropertyKey::Computed(key) => to_property_key(&self.evaluate(key, scope)?),
                        PropertyKey::Spread => {
                            let source = self.evaluate(&property.value, scope)?;
                            copy_data_properties(&object, &source)?;
                            continue;
                        }
                    };
                    let value = self.evaluate(&property.value, scope)?;
                    object.set(key, value);
                }
                Ok(Value::Object(object))
            }
            Expr::Array(elements) => {
                let array = Object::new();
                // A literal with a spread is built incrementally by the VM
                // from an empty array, whose `length` is already defined.
                // Define it first here too so both engines produce the same
                // property order.
                if elements
                    .iter()
                    .any(|element| matches!(element, Some(Expr::Spread(_))))
                {
                    array.set("length", Value::Number(0.0));
                }
                let mut length = 0usize;
                for element in elements {
                    match element {
                        Some(Expr::Spread(source)) => {
                            let source = self.evaluate(source, scope)?;
                            for value in spread_values(&source)? {
                                set_array_property(&array, &length.to_string(), value)?;
                                length += 1;
                            }
                        }
                        Some(element) => {
                            let value = self.evaluate(element, scope)?;
                            array.set(length.to_string(), value);
                            length += 1;
                        }
                        None => {
                            array.set(length.to_string(), Value::Undefined);
                            length += 1;
                        }
                    }
                }
                array.set("length", Value::Number(length as f64));
                Ok(Value::Array(array))
            }
            Expr::Conditional {
                test,
                consequent,
                alternate,
            } => {
                let test = self.evaluate(test, scope)?;
                if is_truthy(&test) {
                    self.evaluate(consequent, scope)
                } else {
                    self.evaluate(alternate, scope)
                }
            }
            Expr::Sequence(operands) => {
                let mut result = Value::Undefined;
                for operand in operands {
                    result = self.evaluate(operand, scope)?;
                }
                Ok(result)
            }
            Expr::Template {
                quasis,
                expressions,
            } => {
                let mut parts = quasis.iter();
                let mut text = parts.next().cloned().unwrap_or_default();
                for (expression, quasi) in expressions.iter().zip(parts) {
                    let value = self.evaluate(expression, scope)?;
                    text = binary(BinaryOperator::Add, &Value::String(text), &value)?.to_string();
                    text.push_str(quasi);
                }
                Ok(Value::String(text))
            }
            Expr::Update {
                target,
                operator,
                prefix,
            } => self.evaluate_update(target, *operator, *prefix, scope),
            Expr::CompoundAssign {
                target,
                operator,
                value,
            } => self.evaluate_compound(target, *operator, value, scope),
            Expr::Delete(operand) => match &**operand {
                Expr::Member {
                    object, property, ..
                } => {
                    let target = self.evaluate(object, scope)?;
                    let key = self.property_key(property, scope)?;
                    delete_property(&target, &key).map(Value::Boolean)
                }
                other => {
                    self.evaluate(other, scope)?;
                    Ok(Value::Boolean(true))
                }
            },
            Expr::OptionalChain(chain) => Ok(self
                .evaluate_chain(chain, scope)?
                .unwrap_or(Value::Undefined)),
            Expr::OptionalMember { .. } | Expr::OptionalCall { .. } => Err(JsError::runtime(
                "optional access outside an optional chain",
            )),
            Expr::Spread(_) => Err(JsError::runtime(
                "spread outside an array, call, or object literal",
            )),
            Expr::DestructuringAssign { .. }
            | Expr::Await(_)
            | Expr::Yield { .. }
            | Expr::TaggedTemplate { .. }
            | Expr::NewTarget
            | Expr::ArgumentsFrom(_)
            | Expr::SuperComputedMember(_) => Err(unsupported_here(
                "destructuring, `await`, `yield`, tagged templates, `new.target`, and rest parameters",
            )),
        }
    }

    /// Evaluates the call arguments in order, expanding each spread.
    fn evaluate_arguments(&mut self, arguments: &[Expr], scope: &ScopeRef) -> JsResult<Vec<Value>> {
        let mut values = Vec::with_capacity(arguments.len());
        for argument in arguments {
            if let Expr::Spread(source) = argument {
                let source = self.evaluate(source, scope)?;
                values.extend(spread_values(&source)?);
            } else {
                values.push(self.evaluate(argument, scope)?);
            }
        }
        Ok(values)
    }

    /// Calls an already-evaluated callee, describing `callee` in the error
    /// when the value is not a function.
    fn call_value_with_this(
        &mut self,
        function: Value,
        callee: &Expr,
        receiver: Value,
        arguments: &[Value],
    ) -> JsResult<Value> {
        let Value::Function(function) = function else {
            let description = match describe(callee) {
                Some(path) => format!("`{path}`"),
                None => "expression".to_owned(),
            };
            return Err(JsError::with_context(
                crate::JsErrorCategory::Runtime,
                format!("{description} is not a function"),
                "function call",
            ));
        };
        self.call_with_this(&function, receiver, arguments)
    }

    /// Evaluates a call's callee, returning the function value and the
    /// receiver when the callee is a member expression.
    fn evaluate_callee(&mut self, callee: &Expr, scope: &ScopeRef) -> JsResult<(Value, Value)> {
        match callee {
            Expr::Member {
                object, property, ..
            } => {
                let receiver = self.evaluate(object, scope)?;
                let key = self.property_key(property, scope)?;
                let function = read_member(&receiver, &key)?;
                Ok((function, receiver))
            }
            Expr::OptionalMember { object, property } => {
                let receiver = self.evaluate(object, scope)?;
                if is_nullish(&receiver) {
                    return Ok((Value::Undefined, Value::Undefined));
                }
                let key = self.property_key(property, scope)?;
                let function = read_member(&receiver, &key)?;
                Ok((function, receiver))
            }
            other => Ok((self.evaluate(other, scope)?, Value::Undefined)),
        }
    }

    /// Like [`Self::evaluate_callee`], but for a link inside an optional chain:
    /// returns `None` when a `?.` base was nullish.
    fn evaluate_chain_callee(
        &mut self,
        callee: &Expr,
        scope: &ScopeRef,
    ) -> JsResult<Option<(Value, Value)>> {
        match callee {
            Expr::Member {
                object, property, ..
            } => {
                let Some(receiver) = self.evaluate_chain(object, scope)? else {
                    return Ok(None);
                };
                let key = self.property_key(property, scope)?;
                let function = read_member(&receiver, &key)?;
                Ok(Some((function, receiver)))
            }
            Expr::OptionalMember { object, property } => {
                let Some(receiver) = self.evaluate_chain(object, scope)? else {
                    return Ok(None);
                };
                if is_nullish(&receiver) {
                    return Ok(None);
                }
                let key = self.property_key(property, scope)?;
                let function = read_member(&receiver, &key)?;
                Ok(Some((function, receiver)))
            }
            other => {
                let Some(function) = self.evaluate_chain(other, scope)? else {
                    return Ok(None);
                };
                Ok(Some((function, Value::Undefined)))
            }
        }
    }

    /// Evaluates a link of an optional chain, returning `None` when a `?.`
    /// inside it found a `null` or `undefined` base.
    fn evaluate_chain(&mut self, expression: &Expr, scope: &ScopeRef) -> JsResult<Option<Value>> {
        match expression {
            Expr::OptionalMember { object, property } => {
                let Some(target) = self.evaluate_chain(object, scope)? else {
                    return Ok(None);
                };
                if is_nullish(&target) {
                    return Ok(None);
                }
                let key = self.property_key(property, scope)?;
                read_member(&target, &key).map(Some)
            }
            Expr::Member {
                object, property, ..
            } => {
                let Some(target) = self.evaluate_chain(object, scope)? else {
                    return Ok(None);
                };
                let key = self.property_key(property, scope)?;
                read_member(&target, &key).map(Some)
            }
            Expr::OptionalCall { callee, arguments } => {
                let Some((function, receiver)) = self.evaluate_chain_callee(callee, scope)? else {
                    return Ok(None);
                };
                if is_nullish(&function) {
                    return Ok(None);
                }
                let arguments = self.evaluate_arguments(arguments, scope)?;
                self.call_value_with_this(function, callee, receiver, &arguments)
                    .map(Some)
            }
            Expr::Call {
                callee, arguments, ..
            } => {
                let Some((function, receiver)) = self.evaluate_chain_callee(callee, scope)? else {
                    return Ok(None);
                };
                let arguments = self.evaluate_arguments(arguments, scope)?;
                self.call_value_with_this(function, callee, receiver, &arguments)
                    .map(Some)
            }
            other => self.evaluate(other, scope).map(Some),
        }
    }

    /// Evaluates `++x`, `x++`, `--x`, or `x--`.
    fn evaluate_update(
        &mut self,
        target: &Expr,
        operator: UpdateOperator,
        prefix: bool,
        scope: &ScopeRef,
    ) -> JsResult<Value> {
        let step = match operator {
            UpdateOperator::Increment => BinaryOperator::Add,
            UpdateOperator::Decrement => BinaryOperator::Subtract,
        };
        match target {
            Expr::Identifier(name) => {
                let old = unary(UnaryOperator::Plus, &read(scope, name)?);
                let new = binary(step, &old, &Value::Number(1.0))?;
                assign(scope, name, new.clone())?;
                Ok(if prefix { new } else { old })
            }
            Expr::Member {
                object, property, ..
            } => {
                let target = self.evaluate(object, scope)?;
                let key = self.property_key(property, scope)?;
                let old = unary(UnaryOperator::Plus, &read_member(&target, &key)?);
                let new = binary(step, &old, &Value::Number(1.0))?;
                write_member(&target, key, new.clone())?;
                Ok(if prefix { new } else { old })
            }
            _ => Err(JsError::runtime("Invalid update target")),
        }
    }

    /// Evaluates a compound assignment such as `x += 1` or `o.a ??= 2`.
    fn evaluate_compound(
        &mut self,
        target: &Expr,
        operator: AssignmentOperator,
        value: &Expr,
        scope: &ScopeRef,
    ) -> JsResult<Value> {
        match target {
            Expr::Identifier(name) => {
                let old = read(scope, name)?;
                let Some(new) = self.combine(&old, operator, value, scope)? else {
                    return Ok(old);
                };
                assign(scope, name, new.clone())?;
                Ok(new)
            }
            Expr::Member {
                object, property, ..
            } => {
                let target = self.evaluate(object, scope)?;
                let key = self.property_key(property, scope)?;
                let old = read_member(&target, &key)?;
                let Some(new) = self.combine(&old, operator, value, scope)? else {
                    return Ok(old);
                };
                write_member(&target, key, new.clone())?;
                Ok(new)
            }
            _ => Err(JsError::runtime("Invalid assignment target")),
        }
    }

    /// Computes the value a compound assignment stores, or `None` when a
    /// logical operator leaves the target alone without evaluating `value`.
    fn combine(
        &mut self,
        old: &Value,
        operator: AssignmentOperator,
        value: &Expr,
        scope: &ScopeRef,
    ) -> JsResult<Option<Value>> {
        match operator {
            AssignmentOperator::Binary(operator) => {
                let right = self.evaluate(value, scope)?;
                binary(operator, old, &right).map(Some)
            }
            AssignmentOperator::Logical(operator) => {
                let assigns = match operator {
                    LogicalOperator::And => is_truthy(old),
                    LogicalOperator::Or => !is_truthy(old),
                    LogicalOperator::Nullish => is_nullish(old),
                };
                if assigns {
                    self.evaluate(value, scope).map(Some)
                } else {
                    Ok(None)
                }
            }
        }
    }

    /// Evaluates a member expression's property to its string key.
    fn property_key(&mut self, property: &MemberProperty, scope: &ScopeRef) -> JsResult<String> {
        match property {
            MemberProperty::Named(name) => Ok(name.clone()),
            MemberProperty::Computed(key) => Ok(to_property_key(&self.evaluate(key, scope)?)),
        }
    }

    fn call(&mut self, function: &Function, arguments: &[Value]) -> JsResult<Value> {
        self.call_with_this(function, Value::Undefined, arguments)
    }

    /// Applies `new` to `function`.
    ///
    /// Script functions run in this interpreter, so the call depth and stack
    /// limits keep covering them, with a fresh plain object as `this`. An
    /// object returned by the body replaces that instance, as in JavaScript.
    /// Other kinds are delegated to [`Function::construct`].
    fn construct(&mut self, function: &Function, arguments: &[Value]) -> JsResult<Value> {
        if !matches!(&*function.0, FunctionKind::Script { .. }) {
            return function.construct(arguments);
        }
        let prototype = match function.get_own("prototype") {
            Some(Value::Object(prototype)) => Some(prototype),
            _ => None,
        };
        let instance = Value::Object(Object::with_prototype(prototype));
        let previous_this_enabled = std::mem::replace(&mut self.this_enabled, true);
        let result = self.call_with_this(function, instance.clone(), arguments);
        self.this_enabled = previous_this_enabled;
        Ok(match result? {
            returned @ (Value::Object(_) | Value::Array(_) | Value::Function(_)) => returned,
            _ => instance,
        })
    }

    fn call_with_this(
        &mut self,
        function: &Function,
        receiver: Value,
        arguments: &[Value],
    ) -> JsResult<Value> {
        match &*function.0 {
            FunctionKind::Host { function, .. } => {
                log::trace!("calling host function with {} arguments", arguments.len());
                with_host_this(receiver, || function(arguments))
            }
            FunctionKind::Bytecode { .. } => {
                log::debug!("tree-walk interpreter calling a bytecode function in a nested VM");
                crate::Vm::call_function(function.clone(), receiver, arguments)
            }
            FunctionKind::Script {
                params,
                body,
                closure,
                ordinary_this,
                ..
            } => self.guarded(|interpreter| {
                if interpreter.call_depth >= interpreter.call_depth_limit {
                    log::warn!(
                        "call depth limit of {} reached in the tree-walk interpreter",
                        interpreter.call_depth_limit
                    );
                    return Err(JsError::with_context(
                        crate::JsErrorCategory::Limit,
                        STACK_OVERFLOW,
                        "script function call depth",
                    ));
                }
                interpreter.call_depth += 1;
                log::trace!(
                    "calling script function with {} arguments at depth {}",
                    arguments.len(),
                    interpreter.call_depth
                );
                let scope = child_scope(closure);
                let previous_this = std::mem::replace(&mut interpreter.this_value, receiver);
                let previous_this_enabled = interpreter.this_enabled;
                interpreter.this_enabled |= ordinary_this;
                // Like the VM, `arguments` is an array of the call's
                // arguments (not a mapped arguments object).
                if !params.iter().any(|param| param == "arguments") {
                    declare_var(&scope, "arguments")?;
                    initialize(
                        &scope,
                        "arguments",
                        array_methods::array_from_values(arguments.to_vec()),
                    );
                }
                for (index, param) in params.iter().enumerate() {
                    declare_var(&scope, param)?;
                    initialize(
                        &scope,
                        param,
                        arguments.get(index).cloned().unwrap_or(Value::Undefined),
                    );
                }
                // The depth must be restored on errors too, because a script
                // `catch` can resume execution in the caller.
                let result = interpreter.run_body(&scope, body);
                interpreter.this_value = previous_this;
                interpreter.this_enabled = previous_this_enabled;
                interpreter.call_depth -= 1;
                Ok(match result? {
                    Completion::Return(value) => value,
                    _ => Value::Undefined,
                })
            }),
        }
    }
}

/// The error for class syntax, which only the bytecode VM can run.
fn unsupported_here(construct: &str) -> JsError {
    log::warn!("tree-walk evaluator does not support {construct}");
    JsError::with_context(
        crate::JsErrorCategory::Runtime,
        format!("{construct} is only supported by the bytecode compiler"),
        "tree-walk evaluator",
    )
}

/// Describes an identifier or a chain of `.name` accesses on one, such as
/// `console.log`, for error messages. Other expressions return `None`.
fn describe(expression: &Expr) -> Option<String> {
    match expression {
        Expr::Identifier(name) => Some(name.clone()),
        Expr::Member {
            object,
            property: MemberProperty::Named(name),
            ..
        } => describe(object).map(|path| format!("{path}.{name}")),
        _ => None,
    }
}

/// The error for reading or setting property `key` of a non-object value.
pub(crate) fn non_object(value: &Value, action: &str, key: &str, context: &str) -> JsError {
    let kind = match value {
        Value::Undefined => "undefined",
        Value::Null => "null",
        Value::Boolean(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Function(_) => "a function",
        Value::Object(_) => "an object",
        Value::Array(_) => "an array",
    };
    JsError::with_context(
        crate::JsErrorCategory::Runtime,
        format!("Cannot {action} property `{key}` of {kind}"),
        context,
    )
}

/// Declares every `var` in a function or script body, including those nested
/// in blocks and control flow, but not those inside nested functions.
fn hoist_var_declarations(scope: &ScopeRef, statements: &[Statement]) -> JsResult<()> {
    for statement in statements.iter().flat_map(Statement::declaration_entries) {
        match statement {
            Statement::VariableDeclaration {
                kind: VarKind::Var,
                name,
                ..
            } => declare_var(scope, name)?,
            Statement::Block(statements) => hoist_var_declarations(scope, statements)?,
            Statement::If {
                then_branch,
                else_branch,
                ..
            } => {
                hoist_var_declarations(scope, std::slice::from_ref(then_branch))?;
                if let Some(else_branch) = else_branch {
                    hoist_var_declarations(scope, std::slice::from_ref(else_branch))?;
                }
            }
            Statement::While { body, .. } => {
                hoist_var_declarations(scope, std::slice::from_ref(body))?;
            }
            Statement::For { init, body, .. } => {
                if let Some(init) = init {
                    hoist_var_declarations(scope, std::slice::from_ref(init))?;
                }
                hoist_var_declarations(scope, std::slice::from_ref(body))?;
            }
            Statement::Try {
                block,
                handler,
                finalizer,
            } => {
                hoist_var_declarations(scope, block)?;
                if let Some(clause) = handler {
                    hoist_var_declarations(scope, &clause.body)?;
                }
                if let Some(statements) = finalizer {
                    hoist_var_declarations(scope, statements)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Declares the `let`, `const`, and function declarations that appear
/// directly in `statements`. `let`/`const` start uninitialized. Functions are
/// bound immediately: `var`-style in a function or script body, block scoped
/// otherwise.
fn hoist_lexical_declarations(
    scope: &ScopeRef,
    statements: &[Statement],
    function_body: bool,
) -> JsResult<()> {
    for statement in statements.iter().flat_map(Statement::declaration_entries) {
        match statement {
            Statement::VariableDeclaration {
                kind: kind @ (VarKind::Let | VarKind::Const),
                name,
                ..
            } => declare_lexical(scope, name, *kind == VarKind::Let, None)?,
            Statement::FunctionDeclaration {
                name, params, body, ..
            } => {
                let function = Value::Function(Function::script(
                    name.clone(),
                    params.clone(),
                    body.clone(),
                    Arc::clone(scope),
                    false,
                ));
                if function_body {
                    declare_var(scope, name)?;
                    initialize(scope, name, function);
                } else {
                    declare_lexical(scope, name, true, Some(function))?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}
