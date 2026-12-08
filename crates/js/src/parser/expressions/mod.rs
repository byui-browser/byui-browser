mod assignment;
mod binary_operator;
mod call;
mod logical;
mod object;
mod unary;

pub(in crate::parser) use call::property_name;

use super::{ParseResult, Parser};
use crate::ast::{ArrowBody, Expr, FunctionFlags, LogicalOperator, Statement};
use crate::lexer::Token;

/// Parses an expression, returning it with the depth of its tree.
///
/// At `minimum_precedence` 0 this is a full assignment expression: it also
/// accepts `=`, compound assignment, and `?:`. The comma operator is handled
/// by [`Parser::parse_sequence`](super::Parser).
pub(super) fn parse(parser: &mut Parser<'_>, minimum_precedence: u8) -> ParseResult<(Expr, usize)> {
    if minimum_precedence == 0 {
        if let Some(is_async) = arrow_start(parser) {
            return parse_arrow(parser, is_async);
        }
        if parser.in_generator
            && matches!(parser.peek(), Some(Token::Identifier(name)) if name == "yield")
        {
            return parse_yield(parser);
        }
    }
    let (mut left, mut depth) = unary::parse(parser)?;
    // The last `||`, `&&`, or `??` applied at this level, so that `??` is
    // never mixed with the others without parentheses.
    let mut last_logical: Option<LogicalOperator> = None;
    loop {
        if minimum_precedence == 0
            && parser.peek() == Some(&Token::Assign)
            && matches!(left, Expr::Array(_) | Expr::Object(_))
        {
            let Some(pattern) = super::patterns::expression_to_pattern(left) else {
                return Err(parser.error("Invalid destructuring assignment target", "assignment"));
            };
            parser.advance();
            let (value, value_depth) = parser.parse_expression_with_depth(0)?;
            depth = parser.node_depth(depth.max(value_depth) + 1, "assignment")?;
            left = Expr::DestructuringAssign {
                pattern: Box::new(pattern),
                value: Box::new(value),
            };
        } else if minimum_precedence == 0 && parser.peek() == Some(&Token::Assign) {
            if !is_assignment_target(&left) {
                return Err(parser.error(
                    "Assignment target must be an identifier or member expression",
                    "assignment",
                ));
            }
            parser.advance();
            let (value, value_depth) = parser.parse_expression_with_depth(0)?;
            depth = parser.node_depth(depth.max(value_depth) + 1, "assignment")?;
            left = assignment::build(left, value);
        } else if minimum_precedence == 0
            && let Some(operator) = parser.peek().and_then(assignment::compound_operator)
        {
            if !is_assignment_target(&left) {
                return Err(parser.error(
                    "Assignment target must be an identifier or member expression",
                    "compound assignment",
                ));
            }
            parser.advance();
            let (value, value_depth) = parser.parse_expression_with_depth(0)?;
            depth = parser.node_depth(depth.max(value_depth) + 1, "compound assignment")?;
            left = assignment::build_compound(left, operator, value);
        } else if minimum_precedence == 0 && parser.peek() == Some(&Token::Question) {
            parser.advance();
            let (consequent, consequent_depth) = parser.parse_expression_with_depth(0)?;
            parser.expect(&Token::Colon, "conditional expression")?;
            let (alternate, alternate_depth) = parser.parse_expression_with_depth(0)?;
            depth = parser.node_depth(
                depth.max(consequent_depth).max(alternate_depth) + 1,
                "conditional expression",
            )?;
            left = Expr::Conditional {
                test: Box::new(left),
                consequent: Box::new(consequent),
                alternate: Box::new(alternate),
            };
        } else if matches!(parser.peek(), Some(Token::RegExp { .. })) && parser.source.is_some() {
            // The lexer guessed a regular expression where a division is.
            parser.relex_as_division();
            continue;
        } else if let Some(operator) = parser.peek().and_then(binary_operator::from_token) {
            if operator.precedence() < minimum_precedence {
                break;
            }
            parser.advance();
            let (right, right_depth) =
                parser.parse_expression_with_depth(operator.right_precedence())?;
            depth = parser.node_depth(depth.max(right_depth) + 1, "expression")?;
            left = operator.build(left, right);
        } else if let Some(operator) = parser.peek().and_then(logical::from_token) {
            if operator.precedence() < minimum_precedence {
                break;
            }
            if let Some(previous) = last_logical
                && (previous == LogicalOperator::Nullish) != (operator == LogicalOperator::Nullish)
            {
                return Err(parser.error(
                    "Cannot mix `??` with `||` or `&&` without parentheses",
                    "logical expression",
                ));
            }
            last_logical = Some(operator);
            parser.advance();
            let (right, right_depth) =
                parser.parse_expression_with_depth(operator.right_precedence())?;
            depth = parser.node_depth(depth.max(right_depth) + 1, "expression")?;
            left = operator.build(left, right);
        } else {
            break;
        }
    }
    Ok((left, depth))
}

/// Builds `target = value` when `target` is an identifier or member
/// expression, or returns `None` for any other target.
///
/// Used by `for (target in ...)` / `for (target of ...)` heads, which
/// assign each key or value to an existing binding or property.
pub(in crate::parser) fn simple_assignment(target: Expr, value: Expr) -> Option<Expr> {
    is_assignment_target(&target).then(|| assignment::build(target, value))
}

/// Whether `expression` may be assigned to or updated.
fn is_assignment_target(expression: &Expr) -> bool {
    matches!(expression, Expr::Identifier(_) | Expr::Member { .. })
}

/// Whether an arrow function starts here: `name =>`, `(...) =>`, or either
/// after `async`. Returns whether the arrow is `async`.
fn arrow_start(parser: &Parser<'_>) -> Option<bool> {
    let line_break_before = |offset: usize| {
        parser
            .line_terminators_before
            .get(parser.position + offset)
            .copied()
            .unwrap_or(false)
    };
    let is_async = matches!(parser.peek(), Some(Token::Identifier(name)) if name == "async")
        && matches!(
            parser.peek_at(1),
            Some(Token::Identifier(_) | Token::LeftParen)
        )
        && !line_break_before(1);
    let start = usize::from(is_async);
    match parser.peek_at(start) {
        Some(Token::Identifier(_)) => (parser.peek_at(start + 1) == Some(&Token::Arrow)
            && !line_break_before(start + 1))
        .then_some(is_async),
        Some(Token::LeftParen) => {
            let close = matching_paren(parser, start)?;
            (parser.peek_at(close + 1) == Some(&Token::Arrow) && !line_break_before(close + 1))
                .then_some(is_async)
        }
        _ => None,
    }
}

/// The offset of the `)` matching the `(` at `open`, counting every bracket
/// kind so nested literals and calls are skipped.
fn matching_paren(parser: &Parser<'_>, open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut offset = open;
    loop {
        match parser.peek_at(offset)? {
            Token::LeftParen | Token::LeftBracket | Token::LeftBrace => depth += 1,
            Token::RightParen | Token::RightBracket | Token::RightBrace => {
                depth -= 1;
                if depth == 0 {
                    return (parser.peek_at(offset) == Some(&Token::RightParen)).then_some(offset);
                }
            }
            _ => {}
        }
        offset += 1;
    }
}

fn parse_arrow(parser: &mut Parser<'_>, is_async: bool) -> ParseResult<(Expr, usize)> {
    if is_async {
        parser.advance();
    }
    let flags = FunctionFlags {
        is_async,
        is_generator: false,
    };
    let saved = (parser.in_async, parser.in_generator);
    parser.in_async = is_async;
    parser.in_generator = false;
    let params = if parser.peek() == Some(&Token::LeftParen) {
        parser.parse_parameter_list()
    } else {
        parser
            .identifier("arrow parameter")
            .map(|name| super::patterns::Params {
                names: vec![name],
                prelude: Vec::new(),
            })
    };
    let params = match params {
        Ok(params) => params,
        Err(error) => {
            (parser.in_async, parser.in_generator) = saved;
            return Err(error);
        }
    };
    let arrow = parser.expect(&Token::Arrow, "arrow function");
    parser.function_depth += 1;
    let loops = std::mem::take(&mut parser.loops);
    let breakables = std::mem::take(&mut parser.breakables);
    let parsed_body = arrow.and_then(|()| {
        if parser.peek() == Some(&Token::LeftBrace) {
            Ok(ArrowBody::Block(
                crate::parser::statements::parse_arrow_block(parser)?,
            ))
        } else {
            let (expression, _) = parser.parse_expression_with_depth(0)?;
            Ok(ArrowBody::Expression(Box::new(expression)))
        }
    });
    parser.loops = loops;
    parser.breakables = breakables;
    parser.function_depth -= 1;
    (parser.in_async, parser.in_generator) = saved;
    let body = match parsed_body? {
        ArrowBody::Expression(expression) if !params.prelude.is_empty() => {
            let mut body = vec![Statement::Return(Some(*expression))];
            let params_names = params.apply(&mut body);
            return Ok((
                Expr::ArrowFunction {
                    params: params_names,
                    body: ArrowBody::Block(body),
                    flags,
                },
                1,
            ));
        }
        ArrowBody::Block(mut body) => {
            let names = params.apply(&mut body);
            return Ok((
                Expr::ArrowFunction {
                    params: names,
                    body: ArrowBody::Block(body),
                    flags,
                },
                1,
            ));
        }
        body => body,
    };
    Ok((
        Expr::ArrowFunction {
            params: params.names,
            body,
            flags,
        },
        1,
    ))
}

/// Parses `yield`, `yield value`, or `yield* iterable` in a generator.
fn parse_yield(parser: &mut Parser<'_>) -> ParseResult<(Expr, usize)> {
    parser.advance();
    let delegate = !parser.line_terminator_before_current() && parser.consume(&Token::Multiply);
    let has_argument = delegate
        || !(parser.line_terminator_before_current()
            || matches!(
                parser.peek(),
                None | Some(
                    Token::RightParen
                        | Token::RightBracket
                        | Token::RightBrace
                        | Token::Comma
                        | Token::Semicolon
                        | Token::Colon
                        | Token::Question
                )
            ));
    let (argument, depth) = if has_argument {
        let (argument, depth) = parser.parse_expression_with_depth(0)?;
        (Some(Box::new(argument)), depth)
    } else {
        (None, 0)
    };
    let depth = parser.node_depth(depth + 1, "yield expression")?;
    Ok((Expr::Yield { argument, delegate }, depth))
}
