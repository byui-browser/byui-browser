use super::super::{ParseResult, Parser};
use crate::ast::{Expr, Statement};
use crate::lexer::Token;

pub(super) fn parse(parser: &mut Parser<'_>) -> ParseResult<Statement> {
    parser.expect(&Token::Function, "function declaration")?;
    let name = parser.identifier("function declaration")?;
    let params = parse_params(parser)?;
    let body = parse_body(parser)?;
    Ok(Statement::FunctionDeclaration { name, params, body })
}

pub(in crate::parser) fn parse_expression(parser: &mut Parser<'_>) -> ParseResult<(Expr, usize)> {
    parser.expect(&Token::Function, "function expression")?;
    let name = if matches!(parser.peek(), Some(Token::Identifier(_))) {
        Some(parser.identifier("function expression")?)
    } else {
        None
    };
    let params = parse_params(parser)?;
    let body = parse_body(parser)?;
    Ok((Expr::FunctionExpression { name, params, body }, 1))
}

/// Parses the `(params) { body }` of an object-literal method or accessor
/// into an anonymous function expression. The method name is not bound
/// inside the body, as in JavaScript.
pub(in crate::parser) fn parse_method_function(parser: &mut Parser<'_>) -> ParseResult<Expr> {
    let params = parse_params(parser)?;
    let body = parse_body(parser)?;
    Ok(Expr::FunctionExpression {
        name: None,
        params,
        body,
    })
}

fn parse_body(parser: &mut Parser<'_>) -> ParseResult<Vec<Statement>> {
    parser.function_depth += 1;
    // A plain function nested in a method has no home object for `super`.
    let method_depth = std::mem::take(&mut parser.method_depth);
    let body = super::block::parse(parser);
    parser.method_depth = method_depth;
    parser.function_depth -= 1;
    body
}

/// Parses a parenthesized parameter list, rejecting duplicate names.
pub(super) fn parse_params(parser: &mut Parser<'_>) -> ParseResult<Vec<String>> {
    parser.expect(&Token::LeftParen, "function parameters")?;
    let mut params = Vec::new();
    if !parser.consume(&Token::RightParen) {
        loop {
            if matches!(parser.peek(), Some(Token::Identifier(name)) if params.contains(name)) {
                return Err(parser.error("Duplicate parameter name", "function parameters"));
            }
            params.push(parser.identifier("function parameters")?);
            if !parser.consume(&Token::Comma) {
                break;
            }
        }
        parser.expect(&Token::RightParen, "function parameters")?;
    }
    Ok(params)
}
