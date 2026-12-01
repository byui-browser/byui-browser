use super::super::expressions::property_name;
use super::super::{ParseResult, Parser};
use super::{block, function};
use crate::ast::{
    ClassDefinition, ClassMember, FieldDefinition, MethodDefinition, MethodKind, PropertyKey,
    Statement,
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
        let is_static = matches!(parser.peek(), Some(Token::Identifier(name)) if name == "static")
            && !matches!(
                parser.peek_at(1),
                Some(Token::LeftParen | Token::Assign | Token::Semicolon)
            );
        if is_static {
            parser.advance();
        }
        let kind = if matches!(parser.peek(), Some(Token::Identifier(name)) if name == "get")
            && !matches!(parser.peek_at(1), Some(Token::LeftParen))
        {
            parser.advance();
            MethodKind::Getter
        } else if matches!(parser.peek(), Some(Token::Identifier(name)) if name == "set")
            && !matches!(parser.peek_at(1), Some(Token::LeftParen))
        {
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
        let method = parse_method(parser, key.clone(), is_static, kind)?;
        if matches!(&key, PropertyKey::Named(name) if name == "constructor")
            && kind == MethodKind::Method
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
    if parser.consume(&Token::LeftBracket) {
        let expression = parser.parse_sequence()?;
        parser.expect(&Token::RightBracket, "computed class member name")?;
        Ok(PropertyKey::Computed(Box::new(expression)))
    } else {
        Ok(PropertyKey::Named(property_name(parser, "class body")?))
    }
}

fn parse_method(
    parser: &mut Parser<'_>,
    key: PropertyKey,
    is_static: bool,
    kind: MethodKind,
) -> ParseResult<MethodDefinition> {
    if parser.peek() != Some(&Token::LeftParen) {
        return Err(parser.error("Expected a method", "class body"));
    }
    let params = function::parse_params(parser)?;
    parser.function_depth += 1;
    parser.method_depth += 1;
    let body = block::parse(parser);
    parser.method_depth -= 1;
    parser.function_depth -= 1;
    Ok(MethodDefinition {
        key,
        params,
        body: body?,
        is_static,
        kind,
    })
}
