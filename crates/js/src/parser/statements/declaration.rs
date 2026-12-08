use super::super::{ParseResult, Parser};
use crate::ast::{Pattern, Statement, VarKind};
use crate::lexer::Token;

pub(super) fn parse(parser: &mut Parser<'_>) -> ParseResult<Statement> {
    let kind = match parser.advance() {
        Some(Token::Var) => VarKind::Var,
        Some(Token::Let) => VarKind::Let,
        Some(Token::Const) => VarKind::Const,
        _ => return Err(parser.error("Expected a declaration keyword", "variable declaration")),
    };
    let target = parser.parse_binding_target("variable declaration")?;
    let declaration = finish_list(parser, kind, target)?;
    parser.terminator("variable declaration")?;
    Ok(declaration)
}

/// Parses the rest of a declaration list whose first target was read:
/// the first initializer, then any further `, target = init` declarators.
pub(super) fn finish_list(
    parser: &mut Parser<'_>,
    kind: VarKind,
    target: Pattern,
) -> ParseResult<Statement> {
    let mut declarations = Vec::new();
    let mut target = target;
    loop {
        let init = if parser.consume(&Token::Assign) {
            Some(parser.parse_expression(0)?)
        } else {
            None
        };
        declarations.push(match (target, init) {
            (Pattern::Identifier(name), init) => {
                if kind == VarKind::Const && init.is_none() {
                    return Err(
                        parser.error("Constant requires an initializer", "variable declaration")
                    );
                }
                Statement::VariableDeclaration { kind, name, init }
            }
            (pattern, Some(init)) => Statement::DestructuringDeclaration {
                kind,
                pattern,
                init,
            },
            (_, None) => {
                return Err(parser.error(
                    "Destructuring declaration requires an initializer",
                    "variable declaration",
                ));
            }
        });
        if !parser.consume(&Token::Comma) {
            break;
        }
        target = parser.parse_binding_target("variable declaration")?;
    }
    Ok(if declarations.len() == 1 {
        declarations.pop().expect("one declaration")
    } else {
        Statement::VariableDeclarationList(declarations)
    })
}
