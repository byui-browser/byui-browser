//! The `Function` constructor, `Function.prototype` (`call`, `apply`,
//! `bind`, `toString`), and the global `eval`.
//!
//! `Function(...)` and `eval(...)` compile their source text with the
//! engine's parser and bytecode compiler and run it against the current
//! realm's globals, as indirect (global) eval does.
//!
//! Limitations: `Function.prototype` is an ordinary object rather than a
//! callable function, so `typeof Function.prototype` is `"object"`. `eval`
//! is always indirect: it cannot see the caller's local variables. Source
//! text is not retained, so `toString` prints a placeholder body.

use std::sync::{Arc, OnceLock};

use super::array_methods::elements;
use super::conversions::to_js_string;
use super::intrinsics::{call_function, current_globals, function_prototype, type_error};
use super::{Function, Object, host_this};
use crate::{HostFunction, JsError, JsErrorCategory, JsResult, Value};

fn this_function(method: &str) -> JsResult<Function> {
    match host_this() {
        Value::Function(function) => Ok(function),
        _ => Err(type_error(&format!(
            "Function.prototype.{method} called on a value that is not a function"
        ))),
    }
}

/// The intrinsic `Function.prototype.call`, which the VM recognizes so
/// `f.call(...)` runs `f` in the calling VM.
pub(crate) fn call_intrinsic() -> Function {
    static CALL: OnceLock<Function> = OnceLock::new();
    CALL.get_or_init(|| {
        let function = Function::from_host(
            "call",
            Arc::new(|args| {
                let function = this_function("call")?;
                let this = args.first().cloned().unwrap_or(Value::Undefined);
                call_function(&function, this, args.get(1..).unwrap_or(&[]))
            }),
        );
        function.set_own("length", Value::Number(1.0));
        function
    })
    .clone()
}

/// The intrinsic `Function.prototype.apply`, which the VM also recognizes.
pub(crate) fn apply_intrinsic() -> Function {
    static APPLY: OnceLock<Function> = OnceLock::new();
    APPLY
        .get_or_init(|| {
            let function = Function::from_host(
                "apply",
                Arc::new(|args| {
                    let function = this_function("apply")?;
                    let this = args.first().cloned().unwrap_or(Value::Undefined);
                    let arguments = apply_arguments(args.get(1))?;
                    call_function(&function, this, &arguments)
                }),
            );
            function.set_own("length", Value::Number(2.0));
            function
        })
        .clone()
}

/// The argument list `apply` passes: the elements of an array-like second
/// argument, or none for `null`/`undefined`.
pub(crate) fn apply_arguments(list: Option<&Value>) -> JsResult<Vec<Value>> {
    match list {
        None | Some(Value::Undefined | Value::Null) => Ok(Vec::new()),
        Some(value @ (Value::Array(_) | Value::Object(_))) => elements(value),
        Some(_) => Err(type_error("CreateListFromArrayLike called on non-object")),
    }
}

/// Installs `Function.prototype`'s methods on `prototype`.
pub(super) fn install_prototype(prototype: &Object) {
    let install = |name: &str, function: Function| {
        prototype.set(name, Value::Function(function));
        prototype.set_enumerable(name, false);
    };
    install("call", call_intrinsic());
    install("apply", apply_intrinsic());
    let bind = Function::from_host(
        "bind",
        Arc::new(|args| {
            let function = this_function("bind")?;
            let this = args.first().cloned().unwrap_or(Value::Undefined);
            let arguments = args.get(1..).unwrap_or(&[]).to_vec();
            Ok(Value::Function(Function::bound(function, this, arguments)))
        }),
    );
    bind.set_own("length", Value::Number(1.0));
    install("bind", bind);
    install(
        "toString",
        Function::from_host(
            "toString",
            Arc::new(|_| Ok(Value::String(this_function("toString")?.to_string()))),
        ),
    );
    prototype.set("name", Value::String(String::new()));
    prototype.set("length", Value::Number(0.0));
    prototype.set_enumerable("name", false);
    prototype.set_enumerable("length", false);
}

/// The realm's global object, which global code sees as `this`.
fn global_this(globals: &super::GlobalState) -> Value {
    globals
        .bytecode_load("globalThis")
        .unwrap_or(Value::Undefined)
}

/// Compiles and runs `source` as a global script in the current realm,
/// returning its completion value.
pub(crate) fn evaluate_global_source(source: &str) -> JsResult<Value> {
    let program = crate::parse(source).map_err(|error| {
        JsError::thrown(super::errors::new_error("SyntaxError", &error.to_string()))
    })?;
    let chunk = match crate::bytecode::compile(&program) {
        Ok(chunk) => chunk,
        // Syntax the compiler has not lowered yet runs in the tree-walk
        // interpreter, as top-level realm scripts do.
        Err(error) if error.is_unsupported() => {
            let limits = super::ExecutionLimits::default();
            return match current_globals() {
                Some(globals) => {
                    let this = global_this(&globals);
                    globals.evaluate_with_this(&program, limits, this)
                }
                None => super::evaluate_program_with_limits(&program, limits),
            };
        }
        Err(error) => {
            return Err(JsError::with_context(
                JsErrorCategory::Runtime,
                error.to_string(),
                "compiling eval source",
            ));
        }
    };
    let mut vm = crate::Vm::new();
    match current_globals() {
        Some(globals) => {
            let this = global_this(&globals);
            vm.execute_with_globals_and_this(
                &chunk,
                super::ExecutionLimits::default(),
                globals,
                this,
            )
        }
        None => vm.execute(&chunk),
    }
}

/// The shared `Function` constructor: `Function(p1, ..., body)` compiles a
/// new function in the global scope.
pub(crate) fn function_constructor() -> Function {
    static CONSTRUCTOR: OnceLock<Function> = OnceLock::new();
    CONSTRUCTOR
        .get_or_init(|| {
            let create: HostFunction = Arc::new(|args| {
                let (body, params) = match args.split_last() {
                    Some((body, params)) => (to_js_string(body), params),
                    None => (String::new(), &[][..]),
                };
                let params: Vec<String> = params.iter().map(to_js_string).collect();
                let source = format!(
                    "(function anonymous({}\n) {{\n{body}\n}})",
                    params.join(",")
                );
                evaluate_global_source(&source)
            });
            let constructor = Function::from_host_constructor("Function", create.clone(), create);
            constructor.set_own("length", Value::Number(1.0));
            constructor.set_own("prototype", Value::Object(function_prototype()));
            function_prototype().set("constructor", Value::Function(constructor.clone()));
            function_prototype().set_enumerable("constructor", false);
            constructor
        })
        .clone()
}

/// The global `eval`, evaluating a string argument as a global script and
/// returning any other argument unchanged.
pub(crate) fn eval_function() -> Function {
    static EVAL: OnceLock<Function> = OnceLock::new();
    EVAL.get_or_init(|| {
        Function::from_host(
            "eval",
            Arc::new(|args| match args.first() {
                Some(Value::String(source)) => evaluate_global_source(source),
                Some(other) => Ok(other.clone()),
                None => Ok(Value::Undefined),
            }),
        )
    })
    .clone()
}
