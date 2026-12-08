//! `Promise`: the constructor, `then` / `catch` / `finally`, and the
//! `resolve`, `reject`, `all`, `allSettled`, `race`, and `any` statics.
//!
//! Reactions run as microtasks. When the current realm defines a global
//! `queueMicrotask` function (as a browser window does), each promise job is
//! handed to it, so promise reactions and `queueMicrotask` callbacks share
//! one FIFO queue and run at the host's microtask checkpoints. Otherwise jobs
//! wait in a per-thread queue that [`run_pending_jobs`] drains; the realm
//! entry points in this crate drain it after every script, so jobs run
//! before `Realm::evaluate_script` returns.
//!
//! Limitations: subclassing (`class P extends Promise`) and
//! `Promise.withResolvers` are not supported, `then` always creates a plain
//! promise rather than consulting `constructor[Symbol.species]`, and
//! unhandled rejections are silently dropped.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use super::array_methods::{array_from_values, iterable_values};
use super::intrinsics::{
    call_function, current_globals, get_value_property, type_error, with_globals,
};
use super::{Function, GlobalState, Object, host_this};
use crate::{HostFunction, JsError, JsResult, Value};

#[derive(Clone)]
enum State {
    Pending,
    Fulfilled(Value),
    Rejected(Value),
}

struct Reaction {
    on_fulfilled: Option<Function>,
    on_rejected: Option<Function>,
    derived: Object,
}

/// The native state of a promise object.
struct PromiseData {
    inner: Mutex<(State, Vec<Reaction>)>,
}

thread_local! {
    static PENDING_JOBS: RefCell<VecDeque<Function>> = const { RefCell::new(VecDeque::new()) };
}

/// Queues `job` as a microtask in the current realm.
fn enqueue_job(job: impl FnOnce() + Send + 'static) {
    let globals = current_globals();
    let slot = Mutex::new(Some(job));
    let job_globals = globals.clone();
    let function = Function::from_host(
        "promiseJob",
        Arc::new(move |_| {
            let job = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(job) = job {
                with_globals(job_globals.clone(), job);
            }
            Ok(Value::Undefined)
        }),
    );
    if let Some(queue) = globals.as_ref().and_then(host_queue)
        && call_function(
            &queue,
            Value::Undefined,
            &[Value::Function(function.clone())],
        )
        .is_ok()
    {
        return;
    }
    PENDING_JOBS.with(|jobs| jobs.borrow_mut().push_back(function));
}

/// The realm's `queueMicrotask` function, when the host defines one.
fn host_queue(globals: &GlobalState) -> Option<Function> {
    if !globals.bytecode_has("queueMicrotask") {
        return None;
    }
    match globals.bytecode_load("queueMicrotask") {
        Ok(Value::Function(queue)) => Some(queue),
        _ => None,
    }
}

/// Runs promise jobs queued on this thread without a host microtask queue,
/// including jobs those jobs queue, until none remain.
pub(crate) fn run_pending_jobs() {
    // Bounded so a promise loop that keeps re-queuing cannot hang the host.
    for _ in 0..1_000_000 {
        let Some(job) = PENDING_JOBS.with(|jobs| jobs.borrow_mut().pop_front()) else {
            return;
        };
        let _ = call_function(&job, Value::Undefined, &[]);
    }
}

fn promise_prototype() -> Object {
    static PROTOTYPE: OnceLock<Object> = OnceLock::new();
    PROTOTYPE
        .get_or_init(|| {
            let prototype = Object::new();
            install_prototype(&prototype);
            prototype
        })
        .clone()
}

fn data(value: &Value) -> Option<Arc<PromiseData>> {
    match value {
        Value::Object(object) => object.internal::<PromiseData>(),
        _ => None,
    }
}

/// Creates a pending promise.
pub(crate) fn new_promise() -> Object {
    let promise = Object::with_prototype(Some(promise_prototype()));
    promise.set_internal(Arc::new(PromiseData {
        inner: Mutex::new((State::Pending, Vec::new())),
    }));
    promise
}

/// Settles a pending promise and schedules its reactions.
fn settle(promise: &Object, state: State) {
    let Some(data) = promise.internal::<PromiseData>() else {
        return;
    };
    let reactions = {
        let mut inner = data.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if !matches!(inner.0, State::Pending) {
            return;
        }
        inner.0 = state.clone();
        std::mem::take(&mut inner.1)
    };
    for reaction in reactions {
        schedule_reaction(reaction, state.clone());
    }
}

fn schedule_reaction(reaction: Reaction, state: State) {
    enqueue_job(move || {
        let (handler, argument, fulfilled) = match state {
            State::Fulfilled(value) => (reaction.on_fulfilled, value, true),
            State::Rejected(reason) => (reaction.on_rejected, reason, false),
            State::Pending => return,
        };
        match handler {
            Some(handler) => match call_function(&handler, Value::Undefined, &[argument]) {
                Ok(value) => resolve_with(&reaction.derived, value),
                Err(error) => settle(&reaction.derived, State::Rejected(caught(error))),
            },
            None if fulfilled => resolve_with(&reaction.derived, argument),
            None => settle(&reaction.derived, State::Rejected(argument)),
        }
    });
}

fn caught(error: JsError) -> Value {
    error.into_caught_value()
}

/// The promise resolution procedure: adopts the state of a thenable, or
/// fulfills with any other value.
fn resolve_with(promise: &Object, value: Value) {
    if let Value::Object(object) = &value
        && object == promise
    {
        settle(
            promise,
            State::Rejected(super::errors::new_error(
                "TypeError",
                "Chaining cycle detected for promise",
            )),
        );
        return;
    }
    if matches!(
        value,
        Value::Object(_) | Value::Array(_) | Value::Function(_)
    ) {
        let then = match get_value_property(&value, "then") {
            Ok(then) => then,
            Err(error) => {
                settle(promise, State::Rejected(caught(error)));
                return;
            }
        };
        if let Value::Function(then) = then {
            let promise = promise.clone();
            enqueue_job(move || {
                let (resolve, reject) = resolving_functions(&promise);
                if let Err(error) = call_function(
                    &then,
                    value,
                    &[Value::Function(resolve), Value::Function(reject.clone())],
                ) {
                    let _ = call_function(&reject, Value::Undefined, &[caught(error)]);
                }
            });
            return;
        }
    }
    settle(promise, State::Fulfilled(value));
}

/// A `resolve` / `reject` pair for `promise` that together take effect at
/// most once.
pub(crate) fn resolving_functions(promise: &Object) -> (Function, Function) {
    let done = Arc::new(AtomicBool::new(false));
    let resolve = {
        let (promise, done) = (promise.clone(), Arc::clone(&done));
        Function::from_host(
            "resolve",
            Arc::new(move |args| {
                if !done.swap(true, Ordering::SeqCst) {
                    resolve_with(&promise, args.first().cloned().unwrap_or(Value::Undefined));
                }
                Ok(Value::Undefined)
            }),
        )
    };
    let reject = {
        let promise = promise.clone();
        Function::from_host(
            "reject",
            Arc::new(move |args| {
                if !done.swap(true, Ordering::SeqCst) {
                    settle(
                        &promise,
                        State::Rejected(args.first().cloned().unwrap_or(Value::Undefined)),
                    );
                }
                Ok(Value::Undefined)
            }),
        )
    };
    (resolve, reject)
}

/// `promise.then(on_fulfilled, on_rejected)`, returning the derived promise.
pub(crate) fn then(
    promise: &Object,
    on_fulfilled: Option<Function>,
    on_rejected: Option<Function>,
) -> Object {
    let derived = new_promise();
    let reaction = Reaction {
        on_fulfilled,
        on_rejected,
        derived: derived.clone(),
    };
    if let Some(data) = promise.internal::<PromiseData>() {
        let mut inner = data.inner.lock().unwrap_or_else(PoisonError::into_inner);
        match &inner.0 {
            State::Pending => inner.1.push(reaction),
            state => {
                let state = state.clone();
                drop(inner);
                schedule_reaction(reaction, state);
            }
        }
    }
    derived
}

/// A new promise already rejected with `reason`.
pub(crate) fn promise_reject(reason: Value) -> Object {
    let promise = new_promise();
    settle(&promise, State::Rejected(reason));
    promise
}

/// `Promise.resolve(value)`: `value` itself if it is a promise, otherwise a
/// new promise resolved with it.
pub(crate) fn promise_resolve(value: Value) -> Object {
    if let Value::Object(object) = &value
        && object.internal::<PromiseData>().is_some()
    {
        return object.clone();
    }
    let promise = new_promise();
    resolve_with(&promise, value);
    promise
}

fn function_argument(args: &[Value], index: usize) -> Option<Function> {
    match args.get(index) {
        Some(Value::Function(function)) => Some(function.clone()),
        _ => None,
    }
}

fn this_promise(method: &str) -> JsResult<Object> {
    let this = host_this();
    match &this {
        Value::Object(object) if data(&this).is_some() => Ok(object.clone()),
        _ => Err(type_error(&format!(
            "Promise.prototype.{method} called on incompatible receiver"
        ))),
    }
}

fn host(
    name: &str,
    body: impl Fn(&[Value]) -> JsResult<Value> + Send + Sync + 'static,
) -> Function {
    Function::from_host(name, Arc::new(body))
}

fn install_prototype(prototype: &Object) {
    let method = |name: &str, length: usize, body: HostFunction| {
        let function = Function::from_host(name, body);
        function.set_own("length", Value::Number(length as f64));
        prototype.set(name, Value::Function(function));
        prototype.set_enumerable(name, false);
    };
    prototype.set("@@toStringTag", Value::String("Promise".into()));
    prototype.set_enumerable("@@toStringTag", false);
    method(
        "then",
        2,
        Arc::new(|args| {
            let promise = this_promise("then")?;
            Ok(Value::Object(then(
                &promise,
                function_argument(args, 0),
                function_argument(args, 1),
            )))
        }),
    );
    method(
        "catch",
        1,
        Arc::new(|args| {
            let this = host_this();
            let then_method = get_value_property(&this, "then")?;
            call_function_value(
                &then_method,
                this,
                &[
                    Value::Undefined,
                    args.first().cloned().unwrap_or(Value::Undefined),
                ],
            )
        }),
    );
    method(
        "finally",
        1,
        Arc::new(|args| {
            let promise = this_promise("finally")?;
            let Some(callback) = function_argument(args, 0) else {
                return Ok(Value::Object(then(&promise, None, None)));
            };
            let on_fulfilled = {
                let callback = callback.clone();
                host("", move |args| {
                    let value = args.first().cloned().unwrap_or(Value::Undefined);
                    let result = call_function(&callback, Value::Undefined, &[])?;
                    let keep = host("", move |_| Ok(value.clone()));
                    Ok(Value::Object(then(
                        &promise_resolve(result),
                        Some(keep),
                        None,
                    )))
                })
            };
            let on_rejected = host("", move |args| {
                let reason = args.first().cloned().unwrap_or(Value::Undefined);
                let result = call_function(&callback, Value::Undefined, &[])?;
                let rethrow = host("", move |_| Err(JsError::thrown(reason.clone())));
                Ok(Value::Object(then(
                    &promise_resolve(result),
                    Some(rethrow),
                    None,
                )))
            });
            Ok(Value::Object(then(
                &promise,
                Some(on_fulfilled),
                Some(on_rejected),
            )))
        }),
    );
}

fn call_function_value(callee: &Value, this: Value, args: &[Value]) -> JsResult<Value> {
    match callee {
        Value::Function(function) => call_function(function, this, args),
        _ => Err(type_error("then is not a function")),
    }
}

/// Which combinator a `Promise` static implements.
#[derive(Clone, Copy, PartialEq)]
enum Combinator {
    All,
    AllSettled,
    Any,
}

fn combine(args: &[Value], kind: Combinator) -> JsResult<Value> {
    let items = iterable_values(args.first().unwrap_or(&Value::Undefined))?;
    let result = new_promise();
    let count = items.len();
    let values = Arc::new(Mutex::new(vec![Value::Undefined; count]));
    let remaining = Arc::new(AtomicUsize::new(count));
    let finish = {
        let (result, values) = (result.clone(), Arc::clone(&values));
        move || {
            let values = values
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            let array = array_from_values(values);
            if kind == Combinator::Any {
                let error =
                    super::errors::new_error("AggregateError", "All promises were rejected");
                if let Value::Object(error) = &error {
                    error.set("name", Value::String("AggregateError".into()));
                    error.set("errors", array);
                }
                settle(&result, State::Rejected(error));
            } else {
                resolve_with(&result, array);
            }
        }
    };
    if count == 0 {
        finish();
        return Ok(Value::Object(result));
    }
    let finish = Arc::new(finish);
    for (index, item) in items.into_iter().enumerate() {
        let promise = promise_resolve(item);
        let record = |outcome: &'static str, key: &'static str| {
            let (values, remaining, finish) = (
                Arc::clone(&values),
                Arc::clone(&remaining),
                Arc::clone(&finish),
            );
            host("", move |args| {
                let value = args.first().cloned().unwrap_or(Value::Undefined);
                let stored = if kind == Combinator::AllSettled {
                    let entry = Object::new();
                    entry.set("status", Value::String(outcome.into()));
                    entry.set(key, value);
                    Value::Object(entry)
                } else {
                    value
                };
                values.lock().unwrap_or_else(PoisonError::into_inner)[index] = stored;
                if remaining.fetch_sub(1, Ordering::SeqCst) == 1 {
                    finish();
                }
                Ok(Value::Undefined)
            })
        };
        let settle_result = |rejected: bool| {
            let result = result.clone();
            host("", move |args| {
                let value = args.first().cloned().unwrap_or(Value::Undefined);
                if rejected {
                    settle(&result, State::Rejected(value));
                } else {
                    resolve_with(&result, value);
                }
                Ok(Value::Undefined)
            })
        };
        let (on_fulfilled, on_rejected) = match kind {
            Combinator::All => (record("fulfilled", "value"), settle_result(true)),
            Combinator::AllSettled => (record("fulfilled", "value"), record("rejected", "reason")),
            Combinator::Any => (settle_result(false), record("rejected", "reason")),
        };
        then(&promise, Some(on_fulfilled), Some(on_rejected));
    }
    Ok(Value::Object(result))
}

/// The shared `Promise` constructor and its statics.
pub(crate) fn promise_constructor() -> Function {
    static CONSTRUCTOR: OnceLock<Function> = OnceLock::new();
    CONSTRUCTOR.get_or_init(build_constructor).clone()
}

fn build_constructor() -> Function {
    let constructor = Function::from_host_constructor(
        "Promise",
        Arc::new(|_| {
            Err(type_error(
                "Promise constructor cannot be invoked without 'new'",
            ))
        }),
        Arc::new(|args| {
            let Some(executor) = function_argument(args, 0) else {
                return Err(type_error("Promise resolver is not a function"));
            };
            let promise = new_promise();
            let (resolve, reject) = resolving_functions(&promise);
            if let Err(error) = call_function(
                &executor,
                Value::Undefined,
                &[Value::Function(resolve), Value::Function(reject.clone())],
            ) {
                call_function(&reject, Value::Undefined, &[caught(error)])?;
            }
            Ok(Value::Object(promise))
        }),
    );
    constructor.set_own("length", Value::Number(1.0));
    constructor.set_own("prototype", Value::Object(promise_prototype()));
    promise_prototype().set("constructor", Value::Function(constructor.clone()));
    promise_prototype().set_enumerable("constructor", false);
    let statics = |name: &str, body: HostFunction| {
        let function = Function::from_host(name, body);
        function.set_own("length", Value::Number(1.0));
        constructor.set_own(name, Value::Function(function));
    };
    statics(
        "resolve",
        Arc::new(|args| {
            Ok(Value::Object(promise_resolve(
                args.first().cloned().unwrap_or(Value::Undefined),
            )))
        }),
    );
    statics(
        "reject",
        Arc::new(|args| {
            let promise = new_promise();
            settle(
                &promise,
                State::Rejected(args.first().cloned().unwrap_or(Value::Undefined)),
            );
            Ok(Value::Object(promise))
        }),
    );
    statics("all", Arc::new(|args| combine(args, Combinator::All)));
    statics(
        "allSettled",
        Arc::new(|args| combine(args, Combinator::AllSettled)),
    );
    statics("any", Arc::new(|args| combine(args, Combinator::Any)));
    statics(
        "race",
        Arc::new(|args| {
            let result = new_promise();
            for item in iterable_values(args.first().unwrap_or(&Value::Undefined))? {
                let (resolve, reject) = (result.clone(), result.clone());
                then(
                    &promise_resolve(item),
                    Some(host("", move |args| {
                        resolve_with(&resolve, args.first().cloned().unwrap_or(Value::Undefined));
                        Ok(Value::Undefined)
                    })),
                    Some(host("", move |args| {
                        settle(
                            &reject,
                            State::Rejected(args.first().cloned().unwrap_or(Value::Undefined)),
                        );
                        Ok(Value::Undefined)
                    })),
                );
            }
            Ok(Value::Object(result))
        }),
    );
    constructor
}
