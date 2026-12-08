//! Generators and async functions.
//!
//! Calling a generator or async function does not enter its frame in the
//! calling VM. The prepared frame becomes a coroutine instead. Each resume runs
//! the frame in a fresh VM, where it is the bottom frame. When the frame
//! reaches [`Instruction::Yield`](crate::bytecode::Instruction::Yield) or
//! [`Instruction::Await`](crate::bytecode::Instruction::Await), its frame,
//! operand stack, and exception handlers are saved back into the coroutine.
//!
//! A generator object's `next`, `throw`, and `return` methods resume it.
//! An async function returns a promise and resumes itself from the
//! reactions of each awaited value.
//!
//! Limitations: `return()` on a suspended generator finishes it without
//! running its pending `finally` blocks, and `yield*` forwards only `next`,
//! not `throw` or `return`, to the inner iterator. Async generators are
//! rejected by the compiler.

use super::{Frame, Handler, Vm};
use crate::runtime::{ExecutionLimits, Function, Object, host_this, promise};
use crate::{JsError, JsResult, Value};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// Why a coroutine frame stopped running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Suspend {
    /// `yield`: the value goes to the generator's caller.
    Yield,
    /// `await`: the value is awaited before the body continues.
    Await,
}

/// The saved state of a generator or async function body.
enum State {
    /// Ready to run: not started yet, or suspended at `resume`.
    Ready {
        frame: Box<Frame>,
        stack: Vec<Value>,
        handlers: Vec<Handler>,
        resume: usize,
        started: bool,
    },
    /// Running in some VM right now.
    Running,
    /// Returned or threw; it never runs again.
    Done,
}

/// The internal slot of a generator object, also used for async functions.
struct Coroutine(Mutex<State>);

/// How a coroutine is resumed.
enum Resume {
    /// Continue, with this value as the result of the pending `yield`/`await`.
    Next(Value),
    /// Throw this value at the pending `yield`/`await`.
    Throw(Value),
    /// Finish with this value (generator `return()`).
    Return(Value),
}

/// What a resumed coroutine did.
enum Step {
    /// Suspended at a `yield` with this value.
    Yielded(Value),
    /// Suspended at an `await` of this value.
    Awaiting(Value),
    /// Finished, returning this value.
    Returned(Value),
}

impl Coroutine {
    fn new(frame: Frame) -> Arc<Self> {
        Arc::new(Self(Mutex::new(State::Ready {
            frame: Box::new(frame),
            stack: Vec::new(),
            handlers: Vec::new(),
            resume: 0,
            started: false,
        })))
    }

    /// Runs the body until it next suspends or finishes.
    fn resume(&self, input: Resume) -> JsResult<Step> {
        let taken = {
            let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            std::mem::replace(&mut *state, State::Running)
        };
        let (frame, stack, handlers, resume, started) = match taken {
            State::Ready {
                frame,
                stack,
                handlers,
                resume,
                started,
            } => (frame, stack, handlers, resume, started),
            State::Running => {
                return Err(crate::runtime::intrinsics::type_error(
                    "Generator is already running",
                ));
            }
            State::Done => {
                self.finish();
                return match input {
                    Resume::Next(_) => Ok(Step::Returned(Value::Undefined)),
                    Resume::Return(value) => Ok(Step::Returned(value)),
                    Resume::Throw(value) => Err(JsError::rethrown(value)),
                };
            }
        };
        let start = match input {
            Resume::Return(value) => {
                self.finish();
                return Ok(Step::Returned(value));
            }
            Resume::Throw(value) if !started => {
                self.finish();
                return Err(JsError::rethrown(value));
            }
            other => other,
        };
        let limits = ExecutionLimits::default();
        let globals = crate::runtime::intrinsics::current_globals();
        let mut vm = Vm {
            stack,
            frame: *frame,
            handlers,
            steps_remaining: limits.step_limit,
            loop_iterations_remaining: limits.loop_iteration_limit,
            call_depth_limit: usize::try_from(limits.call_depth_limit).unwrap_or(usize::MAX),
            persistent_globals: globals.is_some(),
            globals: globals.clone(),
            ..Vm::default()
        };
        let result = crate::runtime::intrinsics::with_globals(globals, || {
            let start = match start {
                Resume::Next(value) => {
                    if started {
                        vm.push(value);
                    }
                    resume
                }
                Resume::Throw(value) => vm.unwind(JsError::rethrown(value))?,
                Resume::Return(_) => unreachable!("handled above"),
            };
            vm.run(start)
        });
        match (result, vm.suspended.take()) {
            (Ok(value), Some((kind, resume))) => {
                let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
                *state = State::Ready {
                    frame: Box::new(std::mem::take(&mut vm.frame)),
                    stack: std::mem::take(&mut vm.stack),
                    handlers: std::mem::take(&mut vm.handlers),
                    resume,
                    started: true,
                };
                Ok(match kind {
                    Suspend::Yield => Step::Yielded(value),
                    Suspend::Await => Step::Awaiting(value),
                })
            }
            (result, _) => {
                self.finish();
                result.map(Step::Returned)
            }
        }
    }

    fn finish(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = State::Done;
    }
}

/// Creates the generator object for a call of a generator function whose
/// frame is prepared but not started.
pub(super) fn start_generator(frame: Frame) -> Value {
    let generator = Object::with_prototype(Some(generator_prototype()));
    generator.set_internal(Coroutine::new(frame));
    Value::Object(generator)
}

/// `{ value, done }`, the result object of an iterator step.
fn iterator_result(value: Value, done: bool) -> Value {
    let result = Object::new();
    result.set("value", value);
    result.set("done", Value::Boolean(done));
    Value::Object(result)
}

/// The prototype shared by every generator object, holding `next`,
/// `return`, `throw`, and `Symbol.iterator`.
fn generator_prototype() -> Object {
    static PROTOTYPE: OnceLock<Object> = OnceLock::new();
    PROTOTYPE
        .get_or_init(|| {
            let prototype = Object::new();
            let method = |name: &'static str, make: fn(Value) -> Resume| {
                Value::Function(Function::from_host(
                    name,
                    Arc::new(move |args: &[Value]| {
                        let this = host_this();
                        let coroutine = match &this {
                            Value::Object(object) => object.internal::<Coroutine>(),
                            _ => None,
                        };
                        let Some(coroutine) = coroutine else {
                            return Err(crate::runtime::intrinsics::type_error(&format!(
                                "Generator.prototype.{name} called on incompatible receiver"
                            )));
                        };
                        let input = make(args.first().cloned().unwrap_or(Value::Undefined));
                        Ok(match coroutine.resume(input)? {
                            Step::Yielded(value) => iterator_result(value, false),
                            Step::Returned(value) => iterator_result(value, true),
                            Step::Awaiting(_) => {
                                return Err(JsError::runtime("`await` inside a generator"));
                            }
                        })
                    }),
                ))
            };
            for (name, value) in [
                ("next", method("next", Resume::Next)),
                ("return", method("return", Resume::Return)),
                ("throw", method("throw", Resume::Throw)),
                (
                    "@@iterator",
                    Value::Function(Function::from_host(
                        "[Symbol.iterator]",
                        Arc::new(|_| Ok(host_this())),
                    )),
                ),
                ("@@toStringTag", Value::String("Generator".into())),
            ] {
                prototype.set(name, value);
                prototype.set_enumerable(name, false);
            }
            prototype
        })
        .clone()
}

/// Starts an async function call whose frame is prepared, returning its
/// promise. The body runs synchronously up to its first `await`.
pub(super) fn start_async(frame: Frame) -> Value {
    let result = promise::new_promise();
    let (resolve, reject) = promise::resolving_functions(&result);
    step_async(
        Coroutine::new(frame),
        Resume::Next(Value::Undefined),
        resolve,
        reject,
    );
    Value::Object(result)
}

/// Resumes an async body and arranges the next step, or settles its promise.
fn step_async(coroutine: Arc<Coroutine>, input: Resume, resolve: Function, reject: Function) {
    match coroutine.resume(input) {
        Ok(Step::Awaiting(value)) => {
            let awaited = promise::promise_resolve(value);
            let continuation = |make: fn(Value) -> Resume| {
                let (coroutine, resolve, reject) =
                    (Arc::clone(&coroutine), resolve.clone(), reject.clone());
                Function::from_host(
                    "",
                    Arc::new(move |args: &[Value]| {
                        let value = args.first().cloned().unwrap_or(Value::Undefined);
                        step_async(
                            Arc::clone(&coroutine),
                            make(value),
                            resolve.clone(),
                            reject.clone(),
                        );
                        Ok(Value::Undefined)
                    }),
                )
            };
            promise::then(
                &awaited,
                Some(continuation(Resume::Next)),
                Some(continuation(Resume::Throw)),
            );
        }
        Ok(Step::Returned(value) | Step::Yielded(value)) => {
            let _ = resolve.call_host(&Value::Undefined, &[value]);
        }
        Err(error) => {
            log::debug!("async function rejected: {}", error.message);
            let _ = reject.call_host(&Value::Undefined, &[error.into_caught_value()]);
        }
    }
}
