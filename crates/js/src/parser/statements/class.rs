use super::super::{ParseResult, Parser};
use super::function;
use crate::ast::{
    ClassDefinition, ClassMember, FieldDefinition, FunctionFlags, MethodDefinition, MethodKind,
    PropertyKey, Statement,
};
use crate::lexer::Token;

/// Highest binding power, so `extends` takes a call/member expression and
/// stops before the class body's `{`.
const SUPERCLASS_PRECEDENCE: u8 = u8::MAX;

pub(super) fn parse(parser: &mut Parser<'_>) -> ParseResult<Statement> {
    parser.expect(&Token::Class, "class declaration")?;
    let name = parser.identifier("class declaration")?;
    let class = parse_body(parser, name)?;
    Ok(Statement::ClassDeclaration(Box::new(class)))
}

pub(in crate::parser) fn parse_expression_class(
    parser: &mut Parser<'_>,
) -> ParseResult<crate::ast::Expr> {
    let name = if matches!(parser.peek(), Some(Token::Identifier(_))) {
        parser.identifier("class expression")?
    } else {
        String::new()
    };
    Ok(crate::ast::Expr::Class(Box::new(parse_body(parser, name)?)))
}

fn parse_body(parser: &mut Parser<'_>, name: String) -> ParseResult<ClassDefinition> {
    let superclass = if parser.consume(&Token::Extends) {
        Some(parser.parse_expression(SUPERCLASS_PRECEDENCE)?)
    } else {
        None
    };
    parser.expect(&Token::LeftBrace, "class body")?;
    let mut constructor = None;
    let mut methods = Vec::new();
    let mut static_fields = Vec::new();
    let mut instance_fields = Vec::new();
    let mut member_order = Vec::new();
    while !parser.consume(&Token::RightBrace) {
        if parser.peek().is_none() {
            return Err(parser.error("Expected RightBrace", "class body"));
        }
        // Stray semicolons between members are allowed.
        if parser.consume(&Token::Semicolon) {
            continue;
        }
        // A modifier word followed by one of these is itself the member name.
        let ends_name = |token: Option<&Token>| {
            matches!(
                token,
                Some(Token::LeftParen | Token::Assign | Token::Semicolon | Token::RightBrace)
                    | None
            )
        };
        let is_word = |parser: &Parser<'_>, word: &str| matches!(parser.peek(), Some(Token::Identifier(name)) if name == word);
        if is_word(parser, "static") && parser.peek_at(1) == Some(&Token::LeftBrace) {
            parser.advance();
            let body = function::parse_static_block(parser)?;
            member_order.push(ClassMember::StaticBlock(body));
            continue;
        }
        let is_static = is_word(parser, "static") && !ends_name(parser.peek_at(1));
        if is_static {
            parser.advance();
        }
        let is_async = is_word(parser, "async")
            && !ends_name(parser.peek_at(1))
            && !parser
                .line_terminators_before
                .get(parser.position + 1)
                .copied()
                .unwrap_or(false);
        if is_async {
            parser.advance();
        }
        let is_generator = parser.consume(&Token::Multiply);
        let flags = FunctionFlags {
            is_async,
            is_generator,
        };
        let kind = if !flags.is_coroutine()
            && is_word(parser, "get")
            && !ends_name(parser.peek_at(1))
        {
            parser.advance();
            MethodKind::Getter
        } else if !flags.is_coroutine() && is_word(parser, "set") && !ends_name(parser.peek_at(1)) {
            parser.advance();
            MethodKind::Setter
        } else {
            MethodKind::Method
        };
        let key = property_key(parser)?;
        if parser.peek() != Some(&Token::LeftParen) {
            let initializer = if parser.consume(&Token::Assign) {
                Some(parser.parse_expression(0)?)
            } else {
                None
            };
            parser.terminator("class field")?;
            let field = FieldDefinition { key, initializer };
            member_order.push(ClassMember::Field(field.clone()));
            (if is_static {
                &mut static_fields
            } else {
                &mut instance_fields
            })
            .push(field);
            continue;
        }
        let method = parse_method(parser, key.clone(), is_static, kind, flags)?;
        if matches!(&key, PropertyKey::Named(name) if name == "constructor")
            && kind == MethodKind::Method
            && !flags.is_coroutine()
            && !is_static
        {
            if constructor.is_some() {
                return Err(parser.error("A class may only have one constructor", "class body"));
            }
            constructor = Some(method);
        } else {
            member_order.push(ClassMember::Method(method.clone()));
            methods.push(method);
        }
    }
    Ok(ClassDefinition {
        name,
        superclass,
        constructor,
        methods,
        static_fields,
        instance_fields,
        member_order,
    })
}

fn property_key(parser: &mut Parser<'_>) -> ParseResult<PropertyKey> {
    parser.parse_property_key("class body")
}

fn parse_method(
    parser: &mut Parser<'_>,
    key: PropertyKey,
    is_static: bool,
    kind: MethodKind,
    flags: FunctionFlags,
) -> ParseResult<MethodDefinition> {
    if parser.peek() != Some(&Token::LeftParen) {
        return Err(parser.error("Expected a method", "class body"));
    }
    let (params, body) = function::parse_params_and_body(parser, flags, true)?;
    Ok(MethodDefinition {
        key,
        params,
        body,
        is_static,
        kind,
        flags,
    })
}
