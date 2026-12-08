//! Destructuring patterns, parameter lists, and their lowering.
//!
//! Binding patterns (`let [a, b] = ...`, parameters, `catch` clauses, and
//! `for` heads) are parsed directly. Assignment patterns (`[a, b] = ...`) are
//! first parsed as array or object literals and converted afterwards, as
//! JavaScript's cover grammar does.

use super::{ParseResult, Parser};
use crate::ast::{
    BinaryOperator, Expr, ObjectPropertyKind, Pattern, PatternElement, PatternProperty, Position,
    PropertyKey, Statement, VarKind,
};
use crate::lexer::Token;
use crate::runtime::number_to_string;

/// A parsed parameter list, lowered to plain names and prologue statements.
pub(super) struct Params {
    /// Parameter names in argument order; complex parameters get hidden names.
    pub(super) names: Vec<String>,
    /// Statements that apply defaults, destructuring, and rest parameters,
    /// to run at the start of the body.
    pub(super) prelude: Vec<Statement>,
}

impl Params {
    /// Inserts the prelude into `body` after its directive prologue, so a
    /// leading `"use strict"` is still recognized.
    pub(super) fn apply(self, body: &mut Vec<Statement>) -> Vec<String> {
        if !self.prelude.is_empty() {
            let directives = body
                .iter()
                .take_while(|statement| matches!(statement, Statement::Expression(Expr::String(_))))
                .count();
            body.splice(directives..directives, self.prelude);
        }
        self.names
    }
}

/// The hidden parameter name for the complex parameter at `index`. `%` keeps
/// it out of reach of script identifiers.
fn hidden_param(index: usize) -> String {
    format!("%param{index}")
}

impl Parser<'_> {
    /// Parses `(params)` including the parentheses.
    pub(super) fn parse_parameter_list(&mut self) -> ParseResult<Params> {
        self.expect(&Token::LeftParen, "function parameters")?;
        let mut names: Vec<String> = Vec::new();
        let mut prelude = Vec::new();
        let mut simple = true;
        while !self.consume(&Token::RightParen) {
            let index = names.len();
            if self.consume(&Token::Ellipsis) {
                let target = self.parse_binding_target("rest parameter")?;
                let position = u16::try_from(index)
                    .map_err(|_| self.error("Too many parameters", "function parameters"))?;
                prelude.push(declaration(
                    VarKind::Var,
                    target,
                    Expr::ArgumentsFrom(position),
                ));
                self.expect(&Token::RightParen, "function parameters")?;
                break;
            }
            let (target, default) = self.parse_binding_element("function parameters")?;
            match (target, default) {
                (Pattern::Identifier(name), None) => {
                    if simple && names.contains(&name) {
                        return Err(self.error("Duplicate parameter name", "function parameters"));
                    }
                    names.push(name);
                }
                (Pattern::Identifier(name), Some(default)) => {
                    simple = false;
                    prelude.push(Statement::If {
                        condition: is_undefined(Expr::Identifier(name.clone())),
                        then_branch: Box::new(Statement::Expression(Expr::Assign {
                            name: name.clone(),
                            value: Box::new(default),
                        })),
                        else_branch: None,
                    });
                    names.push(name);
                }
                (pattern, default) => {
                    simple = false;
                    let hidden = hidden_param(index);
                    prelude.push(declaration(
                        VarKind::Var,
                        pattern,
                        with_default(Expr::Identifier(hidden.clone()), default),
                    ));
                    names.push(hidden);
                }
            }
            if !self.consume(&Token::Comma) {
                self.expect(&Token::RightParen, "function parameters")?;
                break;
            }
        }
        Ok(Params { names, prelude })
    }

    /// Parses a binding target: an identifier or an array/object pattern.
    pub(super) fn parse_binding_target(&mut self, context: &'static str) -> ParseResult<Pattern> {
        self.nested(context, |parser| match parser.peek() {
            Some(Token::LeftBracket) => parser.parse_array_binding(),
            Some(Token::LeftBrace) => parser.parse_object_binding(),
            _ => Ok(Pattern::Identifier(parser.identifier(context)?)),
        })
    }

    /// Parses a binding target with an optional `= default`.
    fn parse_binding_element(
        &mut self,
        context: &'static str,
    ) -> ParseResult<(Pattern, Option<Expr>)> {
        let target = self.parse_binding_target(context)?;
        let default = if self.consume(&Token::Assign) {
            Some(self.parse_expression(0)?)
        } else {
            None
        };
        Ok((target, default))
    }

    fn parse_array_binding(&mut self) -> ParseResult<Pattern> {
        self.expect(&Token::LeftBracket, "array pattern")?;
        let mut elements = Vec::new();
        let mut rest = None;
        while !self.consume(&Token::RightBracket) {
            if self.consume(&Token::Comma) {
                elements.push(None);
                continue;
            }
            if self.consume(&Token::Ellipsis) {
                rest = Some(Box::new(self.parse_binding_target("array pattern")?));
                self.expect(&Token::RightBracket, "array pattern")?;
                break;
            }
            let (target, default) = self.parse_binding_element("array pattern")?;
            elements.push(Some(PatternElement { target, default }));
            if !self.consume(&Token::Comma) {
                self.expect(&Token::RightBracket, "array pattern")?;
                break;
            }
        }
        Ok(Pattern::Array { elements, rest })
    }

    fn parse_object_binding(&mut self) -> ParseResult<Pattern> {
        self.expect(&Token::LeftBrace, "object pattern")?;
        let mut properties = Vec::new();
        let mut rest = None;
        while !self.consume(&Token::RightBrace) {
            if self.consume(&Token::Ellipsis) {
                rest = Some(Box::new(Pattern::Identifier(
                    self.identifier("object pattern")?,
                )));
                self.expect(&Token::RightBrace, "object pattern")?;
                break;
            }
            let shorthand = match (self.peek(), self.peek_at(1)) {
                (
                    Some(Token::Identifier(name)),
                    Some(Token::Comma | Token::RightBrace | Token::Assign),
                ) => Some(name.clone()),
                _ => None,
            };
            let property = if let Some(name) = shorthand {
                self.advance();
                let default = if self.consume(&Token::Assign) {
                    Some(self.parse_expression(0)?)
                } else {
                    None
                };
                PatternProperty {
                    key: PropertyKey::Named(name.clone()),
                    target: Pattern::Identifier(name),
                    default,
                }
            } else {
                let key = self.parse_property_key("object pattern")?;
                self.expect(&Token::Colon, "object pattern")?;
                let (target, default) = self.parse_binding_element("object pattern")?;
                PatternProperty {
                    key,
                    target,
                    default,
                }
            };
            properties.push(property);
            if !self.consume(&Token::Comma) {
                self.expect(&Token::RightBrace, "object pattern")?;
                break;
            }
        }
        Ok(Pattern::Object { properties, rest })
    }

    /// Parses a property key: a name (keywords allowed), string, number,
    /// private name, or `[computed]` expression.
    pub(super) fn parse_property_key(&mut self, context: &'static str) -> ParseResult<PropertyKey> {
        Ok(match self.peek() {
            Some(Token::String(text)) => {
                let key = PropertyKey::Named(text.clone());
                self.advance();
                key
            }
            Some(Token::Number(number)) => {
                let key = PropertyKey::Named(number_to_string(*number));
                self.advance();
                key
            }
            Some(Token::PrivateName(name)) => {
                let key = PropertyKey::Named(private_key(name));
                self.advance();
                key
            }
            Some(Token::LeftBracket) => {
                self.advance();
                let key = self.parse_expression(0)?;
                self.expect(&Token::RightBracket, "computed property key")?;
                PropertyKey::Computed(Box::new(key))
            }
            _ => PropertyKey::Named(super::expressions::property_name(self, context)?),
        })
    }
}

/// The internal property key that stands for the private name `#name`.
pub(super) fn private_key(name: &str) -> String {
    format!("[[#{name}]]")
}

/// `value === undefined`.
fn is_undefined(value: Expr) -> Expr {
    Expr::Binary {
        left: Box::new(value),
        operator: BinaryOperator::StrictEqual,
        right: Box::new(Expr::Undefined),
    }
}

/// `value === undefined ? default : value` when a default is present. The
/// value must be side-effect free because it is evaluated twice.
fn with_default(value: Expr, default: Option<Expr>) -> Expr {
    match default {
        None => value,
        Some(default) => Expr::Conditional {
            test: Box::new(is_undefined(value.clone())),
            consequent: Box::new(default),
            alternate: Box::new(value),
        },
    }
}

/// A declaration of `target` initialized with `init`.
pub(super) fn declaration(kind: VarKind, target: Pattern, init: Expr) -> Statement {
    match target {
        Pattern::Identifier(name) => Statement::VariableDeclaration {
            kind,
            name,
            init: Some(init),
        },
        pattern => Statement::DestructuringDeclaration {
            kind,
            pattern,
            init,
        },
    }
}

/// Converts an array or object literal on the left of `=` into an
/// assignment pattern, or returns `None` when it is not a valid target.
pub(super) fn expression_to_pattern(expression: Expr) -> Option<Pattern> {
    match expression {
        Expr::Identifier(name) => Some(Pattern::Identifier(name)),
        member @ Expr::Member { .. } => Some(Pattern::Expression(Box::new(member))),
        Expr::Array(items) => {
            let mut elements = Vec::new();
            let mut rest = None;
            let count = items.len();
            for (index, item) in items.into_iter().enumerate() {
                match item {
                    None => elements.push(None),
                    Some(Expr::Spread(target)) if index + 1 == count => {
                        rest = Some(Box::new(expression_to_pattern(*target)?));
                    }
                    Some(item) => {
                        let (target, default) = element_with_default(item)?;
                        elements.push(Some(PatternElement { target, default }));
                    }
                }
            }
            Some(Pattern::Array { elements, rest })
        }
        Expr::Object(entries) => {
            let mut properties = Vec::new();
            let mut rest = None;
            let count = entries.len();
            for (index, entry) in entries.into_iter().enumerate() {
                if entry.kind != ObjectPropertyKind::Value {
                    return None;
                }
                match entry.key {
                    PropertyKey::Spread if index + 1 == count => {
                        rest = Some(Box::new(expression_to_pattern(entry.value)?));
                    }
                    PropertyKey::Spread => return None,
                    key => {
                        let (target, default) = element_with_default(entry.value)?;
                        properties.push(PatternProperty {
                            key,
                            target,
                            default,
                        });
                    }
                }
            }
            Some(Pattern::Object { properties, rest })
        }
        _ => None,
    }
}

/// Splits `target = default` (parsed as an assignment) into its parts.
fn element_with_default(expression: Expr) -> Option<(Pattern, Option<Expr>)> {
    match expression {
        Expr::Assign { name, value } => Some((Pattern::Identifier(name), Some(*value))),
        Expr::MemberAssign {
            object,
            property,
            value,
        } => Some((
            Pattern::Expression(Box::new(Expr::Member {
                object,
                property,
                position: Position::UNKNOWN,
            })),
            Some(*value),
        )),
        Expr::DestructuringAssign { pattern, value } => Some((*pattern, Some(*value))),
        other => Some((expression_to_pattern(other)?, None)),
    }
}
