//! Guards: the side-effect-free assumptions optimized code may rely on.
//!
//! Optimized code may assume only facts that a [`Guard`] checks. A guard is
//! evaluated against a [`RuntimeEnv`], the concrete values of IR values and
//! locals at that moment. Checking never calls user code, host callbacks, or
//! getters; never writes a property; and never consumes or reorders a value.
//! A failed guard therefore leaves the program exactly as it was, so the VM
//! can resume at the guard's safe point and re-run the guarded operation.

use super::ir::{LocalId, ValueId};
use crate::{Function, Object, Value};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The representation class of a [`Value`], for type guards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueKind {
    /// `undefined`.
    Undefined,
    /// `null`.
    Null,
    /// A boolean.
    Boolean,
    /// A number.
    Number,
    /// A string.
    String,
    /// A function (script or host).
    Function,
    /// A plain object.
    Object,
    /// An array.
    Array,
}

impl ValueKind {
    /// Classifies a value.
    pub fn of(value: &Value) -> Self {
        match value {
            Value::Undefined => Self::Undefined,
            Value::Null => Self::Null,
            Value::Boolean(_) => Self::Boolean,
            Value::Number(_) => Self::Number,
            Value::String(_) => Self::String,
            Value::Function(_) => Self::Function,
            Value::Object(_) => Self::Object,
            Value::Array(_) => Self::Array,
        }
    }
}

/// A shared flag that retires optimized code.
///
/// The artifact owner keeps one clone and each [`Guard::CodeValid`] holds
/// another. Calling [`CodeValidity::invalidate`] (for a changed realm,
/// bytecode, or backend generation) makes every such guard fail, so no new
/// execution continues in invalidated code. Invalidation is permanent.
#[derive(Debug, Clone, Default)]
pub struct CodeValidity(Arc<AtomicBool>);

impl CodeValidity {
    /// Creates a validity flag that is currently valid.
    pub fn new() -> Self {
        Self::default()
    }

    /// Marks the code invalid. Idempotent and visible to every clone.
    pub fn invalidate(&self) {
        self.0.store(true, Ordering::Release);
    }

    /// Whether the code may still be entered or continued.
    pub fn is_valid(&self) -> bool {
        !self.0.load(Ordering::Acquire)
    }
}

impl PartialEq for CodeValidity {
    /// Two flags are equal when they are clones of the same flag.
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// What a property guard assumes about a named property.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropertyAssumption {
    /// The object itself has a plain data property with this name. Accessors
    /// do not satisfy it.
    OwnData,
    /// Neither the object nor any prototype has a property with this name,
    /// so a read yields `undefined` without running code.
    Absent,
}

/// One checkable assumption; see the `jit::guard` module description.
///
/// Values are named by [`ValueId`], so a guard is written against the IR and
/// evaluated against whatever concrete values the backend holds.
#[derive(Debug, Clone, PartialEq)]
pub enum Guard {
    /// `value` has this representation.
    ValueType {
        /// The value tested.
        value: ValueId,
        /// The required representation.
        expected: ValueKind,
    },
    /// `callee` is exactly this function (by identity). The guard keeps the
    /// function alive; a later change may make it weak.
    CallTarget {
        /// The callee value tested.
        callee: ValueId,
        /// The function the code was specialized for.
        expected: Function,
    },
    /// `object` still satisfies `assumption` for the named property.
    ///
    /// The runtime has no hidden classes, so the "shape" assumption is stated
    /// directly about the property. It also fails for any object with host
    /// accessors or property hooks, because their results cannot be checked
    /// without calling host code.
    Property {
        /// The object tested; a plain object or an array.
        object: ValueId,
        /// The property name.
        name: String,
        /// What is assumed about it.
        assumption: PropertyAssumption,
    },
    /// `object`'s prototype is exactly `expected` (`None` for no prototype).
    Prototype {
        /// The object tested; a plain object or an array.
        object: ValueId,
        /// The required prototype identity.
        expected: Option<Object>,
    },
    /// The artifact has not been invalidated.
    CodeValid(CodeValidity),
}

/// Why a [`Guard`] failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardFailureReason {
    /// The environment has no value for a value the guard names. This is a
    /// backend bug and is treated as a failure so execution stays correct.
    MissingValue(ValueId),
    /// A type guard saw a different representation.
    WrongType {
        /// The assumed representation.
        expected: ValueKind,
        /// The representation found.
        found: ValueKind,
    },
    /// A call target guard saw a different function or a non-function.
    WrongCallTarget {
        /// The representation of the value found.
        found: ValueKind,
    },
    /// A property or prototype guard was given a value that is not an
    /// object or array.
    NotAnObject {
        /// The representation found.
        found: ValueKind,
    },
    /// The property's presence or kind differs from the assumption.
    PropertyChanged {
        /// The property name.
        name: String,
    },
    /// The object (or a prototype) has host accessors or hooks, so the guard
    /// cannot decide without running host code.
    HostHooks,
    /// The prototype identity differs.
    PrototypeChanged,
    /// The code artifact was invalidated.
    CodeInvalidated,
}

impl fmt::Display for GuardFailureReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingValue(id) => write!(f, "no runtime value for v{}", id.0),
            Self::WrongType { expected, found } => {
                write!(f, "expected {expected:?} but found {found:?}")
            }
            Self::WrongCallTarget { found } => write!(f, "call target changed (found {found:?})"),
            Self::NotAnObject { found } => write!(f, "expected an object but found {found:?}"),
            Self::PropertyChanged { name } => write!(f, "property `{name}` changed"),
            Self::HostHooks => write!(f, "object has host accessors or hooks"),
            Self::PrototypeChanged => write!(f, "prototype changed"),
            Self::CodeInvalidated => write!(f, "code was invalidated"),
        }
    }
}

/// The concrete runtime values optimized code holds at a safe point.
///
/// A backend fills this in to check guards or to materialize a
/// [`DeoptState`](super::DeoptState). Indexed by [`ValueId`] and [`LocalId`].
#[derive(Debug, Clone, Default)]
pub struct RuntimeEnv {
    values: Vec<Option<Value>>,
    locals: Vec<Option<Value>>,
}

impl RuntimeEnv {
    /// Creates an environment with room for `value_count` values and
    /// `local_count` locals. Every local starts uninitialized (in its
    /// temporal dead zone).
    pub fn new(value_count: u32, local_count: usize) -> Self {
        Self {
            values: vec![None; value_count as usize],
            locals: vec![None; local_count],
        }
    }

    /// Records the concrete value of an IR value. Ignored if `id` is out of
    /// range.
    pub fn set_value(&mut self, id: ValueId, value: Value) {
        if let Some(slot) = self.values.get_mut(id.0 as usize) {
            *slot = Some(value);
        }
    }

    /// Returns the concrete value of an IR value, if recorded.
    pub fn value(&self, id: ValueId) -> Option<&Value> {
        self.values.get(id.0 as usize)?.as_ref()
    }

    /// Records a local's current value; `None` means uninitialized. Ignored
    /// if `id` is out of range.
    pub fn set_local(&mut self, id: LocalId, value: Option<Value>) {
        if let Some(slot) = self.locals.get_mut(id.0 as usize) {
            *slot = value;
        }
    }

    /// Returns a local's current value; `None` means uninitialized or
    /// unknown.
    pub fn local(&self, id: LocalId) -> Option<&Value> {
        self.locals.get(id.0 as usize)?.as_ref()
    }
}

fn host_free(object: &Object) -> bool {
    !object.has_host_hooks()
}

impl Guard {
    /// Evaluates the guard without side effects.
    pub fn check(&self, env: &RuntimeEnv) -> Result<(), GuardFailureReason> {
        let need = |id: ValueId| env.value(id).ok_or(GuardFailureReason::MissingValue(id));
        match self {
            Self::ValueType { value, expected } => {
                let found = ValueKind::of(need(*value)?);
                if found == *expected {
                    Ok(())
                } else {
                    Err(GuardFailureReason::WrongType {
                        expected: *expected,
                        found,
                    })
                }
            }
            Self::CallTarget { callee, expected } => match need(*callee)? {
                Value::Function(found) if found == expected => Ok(()),
                other => Err(GuardFailureReason::WrongCallTarget {
                    found: ValueKind::of(other),
                }),
            },
            Self::Property {
                object,
                name,
                assumption,
            } => {
                let target = object_of(need(*object)?)?;
                match assumption {
                    PropertyAssumption::OwnData => {
                        if !host_free(&target) {
                            return Err(GuardFailureReason::HostHooks);
                        }
                        if target.get_own(name).is_some() {
                            Ok(())
                        } else {
                            Err(GuardFailureReason::PropertyChanged { name: name.clone() })
                        }
                    }
                    PropertyAssumption::Absent => {
                        let mut current = Some(target);
                        while let Some(link) = current {
                            if !host_free(&link) {
                                return Err(GuardFailureReason::HostHooks);
                            }
                            if link.contains_key(name) || link.get_own(name).is_some() {
                                return Err(GuardFailureReason::PropertyChanged {
                                    name: name.clone(),
                                });
                            }
                            current = link.prototype();
                        }
                        Ok(())
                    }
                }
            }
            Self::Prototype { object, expected } => {
                let target = object_of(need(*object)?)?;
                if target.prototype() == *expected {
                    Ok(())
                } else {
                    Err(GuardFailureReason::PrototypeChanged)
                }
            }
            Self::CodeValid(validity) => {
                if validity.is_valid() {
                    Ok(())
                } else {
                    Err(GuardFailureReason::CodeInvalidated)
                }
            }
        }
    }
}

fn object_of(value: &Value) -> Result<Object, GuardFailureReason> {
    match value {
        Value::Object(object) | Value::Array(object) => Ok(object.clone()),
        other => Err(GuardFailureReason::NotAnObject {
            found: ValueKind::of(other),
        }),
    }
}

/// A guard together with the safe point to resume at if it fails.
#[derive(Debug, Clone, PartialEq)]
pub struct GuardPoint {
    /// The assumption to check.
    pub guard: Guard,
    /// Bytecode offset of the safe point, which must have a
    /// [`DeoptSite`](super::DeoptSite) in the function. The VM resumes by
    /// re-executing the instruction at this offset, so the guard must be
    /// checked before that instruction's effects.
    pub deopt_offset: usize,
}

/// The first failing guard of a [`check_guards`] call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardFailure {
    /// Index of the failing entry in the checked slice.
    pub index: usize,
    /// Safe point to resume at.
    pub deopt_offset: usize,
    /// Why it failed.
    pub reason: GuardFailureReason,
}

/// Checks guards in order and reports the first failure.
///
/// Checking has no side effects, so a failure at any index leaves the
/// program untouched.
pub fn check_guards(points: &[GuardPoint], env: &RuntimeEnv) -> Result<(), GuardFailure> {
    for (index, point) in points.iter().enumerate() {
        point.guard.check(env).map_err(|reason| GuardFailure {
            index,
            deopt_offset: point.deopt_offset,
            reason,
        })?;
    }
    Ok(())
}
