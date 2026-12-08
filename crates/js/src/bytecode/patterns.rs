//! Lowering for destructuring patterns.
//!
//! Every pattern starts with the destructured value on top of the stack and
//! consumes it. Array patterns read through the value's iterator with
//! [`Instruction::IteratorStart`], [`Instruction::IteratorStep`], and
//! [`Instruction::IteratorRest`]; object patterns read properties and use
//! [`Instruction::ObjectRest`] for a rest element.

use super::{CompileError, Compiler, Instruction};
use crate::Value;
use crate::ast::{BinaryOperator, Expr, MemberProperty, Pattern, PropertyKey};
use crate::bytecode::IterationKind;

impl Compiler<'_> {
    /// Destructures the value on top of the stack into `pattern`, popping it.
    /// With `initialize`, identifiers are declarations being initialized;
    /// otherwise they are assigned.
    pub(super) fn compile_pattern(
        &mut self,
        pattern: &Pattern,
        initialize: bool,
    ) -> Result<(), CompileError> {
        self.check_stack()?;
        match pattern {
            Pattern::Identifier(name) => {
                if initialize {
                    self.emit_initialize(name)
                } else {
                    self.compile_store(name)?;
                    self.chunk.emit(Instruction::Pop);
                    Ok(())
                }
            }
            Pattern::Expression(target) => self.compile_target_store(target),
            Pattern::Array { elements, rest } => {
                self.chunk
                    .emit(Instruction::IteratorStart(IterationKind::Of));
                for element in elements {
                    self.chunk.emit(Instruction::IteratorStep);
                    match element {
                        None => {
                            self.chunk.emit(Instruction::Pop);
                        }
                        Some(element) => {
                            if let Some(default) = &element.default {
                                self.emit_default(default)?;
                            }
                            self.compile_pattern(&element.target, initialize)?;
                        }
                    }
                }
                if let Some(rest) = rest {
                    self.chunk.emit(Instruction::IteratorRest);
                    self.compile_pattern(rest, initialize)?;
                }
                self.chunk.emit(Instruction::IteratorEnd);
                Ok(())
            }
            Pattern::Object { properties, rest } => {
                for property in properties {
                    self.chunk.emit(Instruction::Dup);
                    match &property.key {
                        PropertyKey::Named(name) => {
                            let index = self.name_constant(name)?;
                            self.chunk.emit(Instruction::LoadProperty(index));
                        }
                        PropertyKey::Computed(key) => {
                            if rest.is_some() {
                                return Err(CompileError::unsupported(
                                    "computed keys in an object pattern with a rest element",
                                ));
                            }
                            self.compile_expression(key)?;
                            self.chunk.emit(Instruction::LoadComputedProperty);
                        }
                        PropertyKey::Spread => {
                            return Err(CompileError::invalid("invalid object pattern key"));
                        }
                    }
                    if let Some(default) = &property.default {
                        self.emit_default(default)?;
                    }
                    self.compile_pattern(&property.target, initialize)?;
                }
                match rest {
                    Some(rest) => {
                        for property in properties {
                            if let PropertyKey::Named(name) = &property.key {
                                self.constant(Value::String(name.clone()))?;
                            }
                        }
                        let count = u16::try_from(properties.len())
                            .map_err(|_| CompileError::invalid("object pattern is too large"))?;
                        self.chunk.emit(Instruction::ObjectRest(count));
                        self.compile_pattern(rest, initialize)
                    }
                    None => {
                        self.chunk.emit(Instruction::Pop);
                        Ok(())
                    }
                }
            }
        }
    }

    /// Replaces an `undefined` value on top of the stack with `default`.
    fn emit_default(&mut self, default: &Expr) -> Result<(), CompileError> {
        self.chunk.emit(Instruction::Dup);
        self.constant(Value::Undefined)?;
        self.chunk
            .emit(Instruction::Binary(BinaryOperator::StrictEqual));
        let keep = self.emit_placeholder(Instruction::JumpIfFalse(usize::MAX))?;
        self.chunk.emit(Instruction::Pop);
        self.chunk.emit(Instruction::Pop);
        self.compile_expression(default)?;
        let end = self.emit_placeholder(Instruction::Jump(usize::MAX))?;
        self.patch(keep)?;
        self.chunk.emit(Instruction::Pop);
        self.patch(end)
    }

    /// Stores the value on top of the stack into a member expression target,
    /// popping it.
    fn compile_target_store(&mut self, target: &Expr) -> Result<(), CompileError> {
        let Expr::Member {
            object, property, ..
        } = target
        else {
            return Err(CompileError::invalid("invalid destructuring target"));
        };
        self.compile_expression(object)?;
        match property {
            MemberProperty::Named(name) => {
                let index = self.name_constant(name)?;
                self.chunk.emit(Instruction::Swap);
                self.chunk.emit(Instruction::StoreProperty(index));
            }
            MemberProperty::Computed(key) => {
                self.compile_expression(key)?;
                self.chunk.emit(Instruction::Lift(2));
                self.chunk.emit(Instruction::StoreComputedProperty);
            }
        }
        self.chunk.emit(Instruction::Pop);
        Ok(())
    }
}
