use super::super::{ParseResult, Parser};
use crate::ast::{Expr, MemberProperty, Position, Statement, VarKind};
use crate::lexer::Token;

pub(super) fn parse(parser: &mut Parser<'_>) -> ParseResult<Statement> {
    if parser.consume(&Token::For) {
        return parse_for(parser);
    }
    if parser.consume(&Token::Do) {
        parser.loops.push(parser.function_depth);
        let body = body_statement(parser)?;
        parser.loops.pop();
        parser.expect(&Token::While, "do/while statement")?;
        parser.expect(&Token::LeftParen, "do/while condition")?;
        let condition = parser.parse_sequence()?;
        parser.expect(&Token::RightParen, "do/while condition")?;
        parser.terminator("do/while statement")?;
        return Ok(Statement::DoWhile {
            body: Box::new(body),
            condition,
        });
    }
    if parser.consume(&Token::Switch) {
        return parse_switch(parser);
    }
    let is_if = parser.consume(&Token::If);
    if !is_if {
        parser.expect(&Token::While, "while statement")?;
    }
    parser.expect(&Token::LeftParen, "condition")?;
    let condition = parser.parse_sequence()?;
    parser.expect(&Token::RightParen, "condition")?;
    if !is_if {
        parser.loops.push(parser.function_depth);
    }
    let body = body_statement(parser);
    if !is_if {
        parser.loops.pop();
    }
    let body = Box::new(body?);
    if is_if {
        let else_branch = if parser.consume(&Token::Else) {
            Some(Box::new(body_statement(parser)?))
        } else {
            None
        };
        Ok(Statement::If {
            condition,
            then_branch: body,
            else_branch,
        })
    } else {
        Ok(Statement::While { condition, body })
    }
}

fn parse_for(parser: &mut Parser<'_>) -> ParseResult<Statement> {
    let is_await = parser.in_async
        && matches!(parser.peek(), Some(Token::Identifier(name)) if name == "await");
    if is_await {
        parser.advance();
    }
    let statement = parse_for_head(parser)?;
    if !is_await {
        return Ok(statement);
    }
    match statement {
        Statement::ForOf {
            kind,
            name,
            iterable,
            body,
        } => Ok(lower_for_await(kind, name, iterable, *body)),
        _ => Err(parser.error("`for await` requires an `of` loop", "for await statement")),
    }
}

/// Lowers `for await (kind name of iterable) body` to a loop over the
/// iterable's async iterator (or its sync iterator when it has none):
///
/// ```text
/// { let %src = iterable;
///   let %it = %src[Symbol.asyncIterator] ? %src[Symbol.asyncIterator]()
///                                        : %src[Symbol.iterator]();
///   while (true) { let %step = await %it.next(); if (%step.done) break;
///                  kind name = await %step.value; body } }
/// ```
///
/// Limitation: leaving the loop early does not call the iterator's
/// `return()`, and a label on the statement labels the enclosing block, so
/// `continue label` does not target it.
fn lower_for_await(kind: VarKind, name: String, iterable: Expr, body: Statement) -> Statement {
    const SOURCE: &str = "%for-await-source";
    const ITERATOR: &str = "%for-await-iterator";
    const STEP: &str = "%for-await-step";
    let identifier = |name: &str| Box::new(Expr::Identifier(name.to_owned()));
    let member = |object: Box<Expr>, property: MemberProperty| Expr::Member {
        object,
        property,
        position: Position::UNKNOWN,
    };
    let symbol = |name: &str| {
        MemberProperty::Computed(Box::new(member(
            identifier("Symbol"),
            MemberProperty::Named(name.to_owned()),
        )))
    };
    let call = |callee: Expr| Expr::Call {
        callee: Box::new(callee),
        arguments: Vec::new(),
        position: Position::UNKNOWN,
    };
    let iterator = Expr::Conditional {
        test: Box::new(member(identifier(SOURCE), symbol("asyncIterator"))),
        consequent: Box::new(call(member(identifier(SOURCE), symbol("asyncIterator")))),
        alternate: Box::new(call(member(identifier(SOURCE), symbol("iterator")))),
    };
    let step = Expr::Await(Box::new(call(member(
        identifier(ITERATOR),
        MemberProperty::Named("next".into()),
    ))));
    let declare = |kind, name: &str, init| Statement::VariableDeclaration {
        kind,
        name: name.to_owned(),
        init: Some(init),
    };
    Statement::Block(vec![
        declare(VarKind::Let, SOURCE, iterable),
        declare(VarKind::Let, ITERATOR, iterator),
        Statement::While {
            condition: Expr::Boolean(true),
            body: Box::new(Statement::Block(vec![
                declare(VarKind::Let, STEP, step),
                Statement::If {
                    condition: member(identifier(STEP), MemberProperty::Named("done".into())),
                    then_branch: Box::new(Statement::Break(None)),
                    else_branch: None,
                },
                declare(
                    kind,
                    &name,
                    Expr::Await(Box::new(member(
                        identifier(STEP),
                        MemberProperty::Named("value".into()),
                    ))),
                ),
                body,
            ])),
        },
    ])
}

fn parse_for_head(parser: &mut Parser<'_>) -> ParseResult<Statement> {
    parser.expect(&Token::LeftParen, "for statement")?;
    let init = if parser.consume(&Token::Semicolon) {
        None
    } else if matches!(parser.peek(), Some(Token::Var | Token::Let | Token::Const)) {
        let kind = match parser.advance() {
            Some(Token::Var) => crate::ast::VarKind::Var,
            Some(Token::Let) => crate::ast::VarKind::Let,
            Some(Token::Const) => crate::ast::VarKind::Const,
            _ => unreachable!(),
        };
        let target = parser.parse_binding_target("for initializer")?;
        let is_of = !matches!(parser.peek_at(1), Some(Token::Assign)) && consume_of(parser);
        let is_in = !is_of && parser.consume(&Token::In);
        if is_of || is_in {
            let iterable = if is_of {
                parser.parse_expression(0)?
            } else {
                parser.parse_sequence()?
            };
            parser.expect(&Token::RightParen, "for iteration")?;
            parser.loops.push(parser.function_depth);
            let body = body_statement(parser);
            parser.loops.pop();
            let mut body = body?;
            let name = match target {
                crate::ast::Pattern::Identifier(name) => name,
                pattern => {
                    body = Statement::Block(vec![
                        Statement::DestructuringDeclaration {
                            kind,
                            pattern,
                            init: Expr::Identifier(FOR_TARGET_BINDING.into()),
                        },
                        body,
                    ]);
                    FOR_TARGET_BINDING.to_owned()
                }
            };
            let kind = if name == FOR_TARGET_BINDING {
                VarKind::Let
            } else {
                kind
            };
            return Ok(if is_of {
                Statement::ForOf {
                    kind,
                    name,
                    iterable,
                    body: Box::new(body),
                }
            } else {
                Statement::ForIn {
                    kind,
                    name,
                    object: iterable,
                    body: Box::new(body),
                }
            });
        }
        let declaration = super::declaration::finish_list(parser, kind, target)?;
        parser.expect(&Token::Semicolon, "for initializer")?;
        Some(Box::new(declaration))
    } else {
        if let Some(statement) = parse_for_in_of_target(parser)? {
            return Ok(statement);
        }
        let expression = parser.parse_sequence()?;
        parser.expect(&Token::Semicolon, "for initializer")?;
        Some(Box::new(Statement::Expression(expression)))
    };
    let condition = if parser.consume(&Token::Semicolon) {
        None
    } else {
        let expression = parser.parse_sequence()?;
        parser.expect(&Token::Semicolon, "for condition")?;
        Some(expression)
    };
    let update = if parser.consume(&Token::RightParen) {
        None
    } else {
        let expression = parser.parse_sequence()?;
        parser.expect(&Token::RightParen, "for update")?;
        Some(expression)
    };
    parser.loops.push(parser.function_depth);
    let body = body_statement(parser);
    parser.loops.pop();
    Ok(Statement::For {
        init,
        condition,
        update,
        body: Box::new(body?),
    })
}

/// Hidden per-iteration binding that carries each key or value into a
/// `for (target in/of ...)` loop whose target is an existing binding or
/// member expression. `%` keeps it out of reach of script identifiers.
const FOR_TARGET_BINDING: &str = "%for-target";

/// Consumes the contextual keyword `of`, which the lexer produces as an
/// identifier.
fn consume_of(parser: &mut Parser<'_>) -> bool {
    if matches!(parser.peek(), Some(Token::Identifier(name)) if name == "of") {
        parser.advance();
        true
    } else {
        false
    }
}

/// Parses `for (target in object)` or `for (target of iterable)` where the
/// target is an identifier or member expression rather than a declaration.
///
/// The head is tried speculatively; when it is not followed by `in` or `of`
/// the parser rewinds and `None` is returned so the caller parses an ordinary
/// `for (init; condition; update)` head. The loop is lowered to a `let`
/// loop over a hidden binding whose body first assigns that binding to the
/// target, so every engine runs it without a separate AST form. Destructuring
/// targets such as `for ([a, b] of pairs)` assign through a pattern.
fn parse_for_in_of_target(parser: &mut Parser<'_>) -> ParseResult<Option<Statement>> {
    let start = parser.position;
    // Precedence above every binary operator stops the left-hand side before
    // `in`, which would otherwise parse as the relational operator.
    let Ok(target) = parser.parse_expression(u8::MAX) else {
        parser.position = start;
        return Ok(None);
    };
    let is_of = consume_of(parser);
    let is_in = !is_of && parser.consume(&Token::In);
    let assignment = (is_of || is_in)
        .then(|| {
            let value = Expr::Identifier(FOR_TARGET_BINDING.into());
            match target {
                target @ (Expr::Array(_) | Expr::Object(_)) => {
                    super::super::patterns::expression_to_pattern(target).map(|pattern| {
                        Expr::DestructuringAssign {
                            pattern: Box::new(pattern),
                            value: Box::new(value),
                        }
                    })
                }
                target => super::super::expressions::simple_assignment(target, value),
            }
        })
        .flatten();
    let Some(assignment) = assignment else {
        parser.position = start;
        return Ok(None);
    };
    let iterable = if is_of {
        parser.parse_expression(0)?
    } else {
        parser.parse_sequence()?
    };
    parser.expect(&Token::RightParen, "for iteration")?;
    parser.loops.push(parser.function_depth);
    let body = body_statement(parser);
    parser.loops.pop();
    let body = Box::new(Statement::Block(vec![
        Statement::Expression(assignment),
        body?,
    ]));
    let kind = VarKind::Let;
    let name = FOR_TARGET_BINDING.to_owned();
    Ok(Some(if is_of {
        Statement::ForOf {
            kind,
            name,
            iterable,
            body,
        }
    } else {
        Statement::ForIn {
            kind,
            name,
            object: iterable,
            body,
        }
    }))
}

fn parse_switch(parser: &mut Parser<'_>) -> ParseResult<Statement> {
    parser.expect(&Token::LeftParen, "switch expression")?;
    let discriminant = parser.parse_sequence()?;
    parser.expect(&Token::RightParen, "switch expression")?;
    parser.expect(&Token::LeftBrace, "switch statement")?;
    parser.breakables.push(parser.function_depth);
    let mut cases = Vec::new();
    let mut seen_default = false;
    while !parser.consume(&Token::RightBrace) {
        let test = if parser.consume(&Token::Case) {
            Some(parser.parse_sequence()?)
        } else if parser.consume(&Token::Default) {
            if seen_default {
                return Err(parser.error("Duplicate default clause", "switch statement"));
            }
            seen_default = true;
            None
        } else {
            return Err(parser.error("Expected case or default", "switch statement"));
        };
        parser.expect(&Token::Colon, "switch clause")?;
        let mut consequent = Vec::new();
        while !matches!(
            parser.peek(),
            Some(Token::Case | Token::Default | Token::RightBrace) | None
        ) {
            consequent.push(parser.parse_statement()?);
        }
        cases.push(crate::ast::SwitchCase { test, consequent });
    }
    parser.breakables.pop();
    Ok(Statement::Switch {
        discriminant,
        cases,
    })
}

/// Parses a single-statement body, which may not be a lexical or function
/// declaration because it has no block scope to hold the binding.
fn body_statement(parser: &mut Parser<'_>) -> ParseResult<Statement> {
    if matches!(
        parser.peek(),
        Some(Token::Let | Token::Const | Token::Function)
    ) {
        return Err(parser.error(
            "Declaration cannot appear in a single-statement context",
            "statement body",
        ));
    }
    parser.parse_statement()
}
