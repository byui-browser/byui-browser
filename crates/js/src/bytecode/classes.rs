//! Lowering for class definitions.

use super::{CompileError, Compiler, Instruction};
use crate::ast::{
    ClassDefinition, ClassMember, Expr, FieldDefinition, FunctionFlags, MemberProperty, MethodKind,
    PropertyKey, Statement, VarKind,
};
use crate::bytecode::CallableKind;
use std::rc::Rc;

impl Compiler<'_> {
    /// Lowers a class declaration: the class value, then the binding the
    /// class is stored in.
    pub(super) fn compile_class(&mut self, class: &ClassDefinition) -> Result<(), CompileError> {
        self.compile_class_value(class)?;
        self.emit_initialize(&class.name)
    }

    /// Lowers a class expression. A named class expression binds its name
    /// immutably in a private scope around the class body.
    pub(super) fn compile_class_expression(
        &mut self,
        class: &ClassDefinition,
    ) -> Result<(), CompileError> {
        if class.name.is_empty() {
            return self.compile_class_value(class);
        }
        let scope = self.enter_block()?;
        self.add_binding(scope, &class.name, VarKind::Const)?;
        self.chunk.emit(Instruction::EnterScope(1));
        self.emit_scope_declarations(scope)?;
        self.compile_class_value(class)?;
        self.chunk.emit(Instruction::Dup);
        self.emit_initialize(&class.name)?;
        self.chunk.emit(Instruction::ExitScope);
        self.scopes.pop();
        Ok(())
    }

    /// Lowers the class value: the optional superclass, the constructor,
    /// then every member in source order, leaving the class on the stack.
    ///
    /// Instance fields are initialized by the constructor: at its start for
    /// a base class, and right after each `super(...)` call returns for a
    /// derived class. Computed field keys are evaluated at each
    /// construction rather than once. Static field initializers and static
    /// blocks run with the class as `this`.
    fn compile_class_value(&mut self, class: &ClassDefinition) -> Result<(), CompileError> {
        let has_superclass = class.superclass.is_some();
        if let Some(superclass) = &class.superclass {
            self.compile_expression(superclass)?;
        }
        let fields: Option<Rc<[FieldDefinition]>> =
            (!class.instance_fields.is_empty()).then(|| class.instance_fields.clone().into());
        // A derived class with fields needs a real constructor to run them.
        let forwarding;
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
            (None, true) if fields.is_some() => {
                forwarding = [Statement::Expression(Expr::SuperCall {
                    arguments: vec![Expr::Spread(Box::new(Expr::ArgumentsFrom(0)))],
                })];
                (CallableKind::DerivedConstructor, &[][..], &forwarding[..])
            }
            (None, true) => (CallableKind::DefaultDerivedConstructor, &[][..], &[][..]),
            (None, false) => (CallableKind::BaseConstructor, &[][..], &[][..]),
        };
        let template = self.compile_function_with_fields(
            &class.name,
            kind,
            FunctionFlags::default(),
            params,
            body,
            fields,
        )?;
        let function = self.add_function(template)?;
        self.chunk.emit(Instruction::DefineClass {
            function,
            has_superclass,
        });
        for member in &class.member_order {
            match member {
                ClassMember::Method(method) => self.compile_method(method)?,
                ClassMember::Field(field) => {
                    if class
                        .static_fields
                        .iter()
                        .any(|candidate| std::ptr::eq(candidate, field) || candidate == field)
                    {
                        self.compile_static_field(field)?;
                    }
                }
                ClassMember::StaticBlock(body) => {
                    // [class] -> [class, class, block] -> call -> [class]
                    self.chunk.emit(Instruction::Dup);
                    let template = self.compile_function(
                        "<static block>",
                        CallableKind::Method,
                        FunctionFlags::default(),
                        &[],
                        body,
                    )?;
                    let index = self.add_function(template)?;
                    self.chunk.emit(Instruction::MakeFunction(index));
                    self.chunk.emit(Instruction::CallMethod(0));
                    self.chunk.emit(Instruction::Pop);
                }
            }
        }
        Ok(())
    }

    /// Defines one method or accessor on the class beneath it.
    fn compile_method(
        &mut self,
        method: &crate::ast::MethodDefinition,
    ) -> Result<(), CompileError> {
        let template = self.compile_function(
            &method_name(&method.key),
            CallableKind::Method,
            method.flags,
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
            (MethodKind::Method, Some(name)) if method.is_static => {
                Instruction::DefineStaticMethod { function, name }
            }
            (MethodKind::Method, Some(name)) => Instruction::DefineMethod { function, name },
            (MethodKind::Method, None) => Instruction::DefineComputedMethod {
                function,
                is_static: method.is_static,
            },
            (kind, name) => Instruction::DefineAccessor {
                function,
                name: name.unwrap_or(u16::MAX),
                is_setter: kind == MethodKind::Setter,
                is_static: method.is_static,
            },
        });
        Ok(())
    }

    /// Defines a static field on the class beneath it. A non-trivial
    /// initializer runs as a method of the class, so `this` is the class.
    fn compile_static_field(&mut self, field: &FieldDefinition) -> Result<(), CompileError> {
        let computed = match &field.key {
            PropertyKey::Named(_) => false,
            PropertyKey::Computed(key) => {
                self.compile_expression(key)?;
                true
            }
            PropertyKey::Spread => {
                return Err(CompileError::unsupported("spread class member names"));
            }
        };
        match &field.initializer {
            None => self.constant(crate::Value::Undefined)?,
            Some(value) if is_simple(value) => self.compile_expression(value)?,
            Some(value) => {
                // Receiver: the class, beneath the computed key if any.
                if computed {
                    self.chunk.emit(Instruction::Dup2);
                    self.chunk.emit(Instruction::Pop);
                } else {
                    self.chunk.emit(Instruction::Dup);
                }
                let template = self.compile_function(
                    "<static field>",
                    CallableKind::Method,
                    FunctionFlags::default(),
                    &[],
                    &[Statement::Return(Some(value.clone()))],
                )?;
                let index = self.add_function(template)?;
                self.chunk.emit(Instruction::MakeFunction(index));
                self.chunk.emit(Instruction::CallMethod(0));
            }
        }
        match &field.key {
            PropertyKey::Named(name) => {
                let name = self.name_constant(name)?;
                self.chunk.emit(Instruction::DefineStaticField(name));
            }
            _ => {
                self.chunk.emit(Instruction::DefineComputedStaticField);
            }
        }
        Ok(())
    }

    /// Emits `this.key = initializer` for each instance field.
    pub(super) fn emit_field_initializers(
        &mut self,
        fields: &[FieldDefinition],
    ) -> Result<(), CompileError> {
        for field in fields {
            let property = match &field.key {
                PropertyKey::Named(name) => MemberProperty::Named(name.clone()),
                PropertyKey::Computed(key) => MemberProperty::Computed(key.clone()),
                PropertyKey::Spread => {
                    return Err(CompileError::unsupported("spread class member names"));
                }
            };
            self.compile_expression(&Expr::MemberAssign {
                object: Box::new(Expr::This),
                property,
                value: Box::new(field.initializer.clone().unwrap_or(Expr::Undefined)),
            })?;
            self.chunk.emit(Instruction::Pop);
        }
        Ok(())
    }

    /// Lowers `super(arguments)` in a derived constructor, then initializes
    /// the class's instance fields on the new `this`.
    pub(super) fn compile_super_call(&mut self, arguments: &[Expr]) -> Result<(), CompileError> {
        if self.function != Some(CallableKind::DerivedConstructor) {
            return Err(CompileError::invalid(
                "`super(...)` is only valid in a derived class constructor",
            ));
        }
        if arguments
            .iter()
            .any(|argument| matches!(argument, Expr::Spread(_)))
        {
            self.compile_argument_array(arguments)?;
            self.chunk.emit(Instruction::SuperCallSpread);
        } else {
            let count = self.compile_arguments(arguments)?;
            self.chunk.emit(Instruction::SuperCall(count));
        }
        if let Some(fields) = self.field_initializers.clone() {
            self.emit_field_initializers(&fields)?;
        }
        Ok(())
    }
}

/// Whether evaluating `expression` cannot observe `this`, so a static field
/// initializer may run in the class body's own context.
fn is_simple(expression: &Expr) -> bool {
    matches!(
        expression,
        Expr::Number(_)
            | Expr::String(_)
            | Expr::Boolean(_)
            | Expr::Null
            | Expr::Undefined
            | Expr::Identifier(_)
    )
}

fn method_name(key: &PropertyKey) -> String {
    match key {
        PropertyKey::Named(name) => name.clone(),
        _ => "<computed method>".into(),
    }
}
