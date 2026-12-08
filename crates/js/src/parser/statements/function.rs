use super::super::{ParseResult, Parser};
use crate::ast::{Expr, FunctionFlags, Statement};
use crate::lexer::Token;

/// Whether the parser is at `async function` with no line break between.
pub(in crate::parser) fn at_async_function(parser: &Parser<'_>) -> bool {
    matches!(parser.peek(), Some(Token::Identifier(name)) if name == "async")
        && parser.peek_at(1) == Some(&Token::Function)
        && !parser
            .line_terminators_before
            .get(parser.position + 1)
            .copied()
            .unwrap_or(false)
}

/// Consumes an optional `async` (when followed by `function`), `function`,
/// and an optional `*`.
fn function_flags(parser: &mut Parser<'_>, context: &'static str) -> ParseResult<FunctionFlags> {
    let is_async = at_async_function(parser);
    if is_async {
        parser.advance();
    }
    parser.expect(&Token::Function, context)?;
    let is_generator = parser.consume(&Token::Multiply);
    Ok(FunctionFlags {
        is_async,
        is_generator,
    })
}

pub(super) fn parse(parser: &mut Parser<'_>) -> ParseResult<Statement> {
    let flags = function_flags(parser, "function declaration")?;
    let name = parser.identifier("function declaration")?;
    let (params, body) = parse_params_and_body(parser, flags, false)?;
    Ok(Statement::FunctionDeclaration {
        name,
        params,
        body,
        flags,
    })
}

pub(in crate::parser) fn parse_expression(parser: &mut Parser<'_>) -> ParseResult<(Expr, usize)> {
    let flags = function_flags(parser, "function expression")?;
    let name = if matches!(parser.peek(), Some(Token::Identifier(_))) {
        Some(parser.identifier("function expression")?)
    } else {
        None
    };
    let (params, body) = parse_params_and_body(parser, flags, false)?;
    Ok((
        Expr::FunctionExpression {
            name,
            params,
            body,
            flags,
        },
        1,
    ))
}

/// Parses the `(params) { body }` of an object-literal method or accessor
/// into an anonymous function expression. The method name is not bound
/// inside the body, as in JavaScript.
pub(in crate::parser) fn parse_method_function(
    parser: &mut Parser<'_>,
    flags: FunctionFlags,
) -> ParseResult<Expr> {
    let (params, body) = parse_params_and_body(parser, flags, false)?;
    Ok(Expr::FunctionExpression {
        name: None,
        params,
        body,
        flags,
    })
}

/// Parses a parameter list and a block body for a function of `flags`,
/// lowering complex parameters into the body. With `is_method`, `super` is
/// valid in the body.
pub(in crate::parser) fn parse_params_and_body(
    parser: &mut Parser<'_>,
    flags: FunctionFlags,
    is_method: bool,
) -> ParseResult<(Vec<String>, Vec<Statement>)> {
    let saved = (parser.in_async, parser.in_generator);
    parser.in_async = flags.is_async;
    parser.in_generator = flags.is_generator;
    let result = (|| {
        let params = parser.parse_parameter_list()?;
        let mut body = parse_body(parser, is_method)?;
        Ok((params.apply(&mut body), body))
    })();
    (parser.in_async, parser.in_generator) = saved;
    result
}

fn parse_body(parser: &mut Parser<'_>, is_method: bool) -> ParseResult<Vec<Statement>> {
    parser.function_depth += 1;
    // A plain function nested in a method has no home object for `super`.
    let method_depth = std::mem::take(&mut parser.method_depth);
    if is_method {
        parser.method_depth = 1;
    }
    let loops = std::mem::take(&mut parser.loops);
    let breakables = std::mem::take(&mut parser.breakables);
    let body = super::block::parse(parser);
    parser.loops = loops;
    parser.breakables = breakables;
    parser.method_depth = method_depth;
    parser.function_depth -= 1;
    body
}

/// Parses the `{ ... }` of a class `static` block, which runs like a method
/// body with the class as `this`.
pub(in crate::parser) fn parse_static_block(
    parser: &mut Parser<'_>,
) -> ParseResult<Vec<Statement>> {
    let saved = (parser.in_async, parser.in_generator);
    parser.in_async = false;
    parser.in_generator = false;
    let body = parse_body(parser, true);
    (parser.in_async, parser.in_generator) = saved;
    body
}
