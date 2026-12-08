use super::super::{ParseResult, Parser};
use crate::ast::{Expr, FunctionFlags, ObjectProperty, ObjectPropertyKind, PropertyKey};
use crate::lexer::Token;
use crate::runtime::number_to_string;

/// Parses an object literal such as
/// `{ a: 1, 'b': 2, 3: x, [key]: y, a, m() {}, get g() {}, set g(v) {} }`.
/// A trailing comma is allowed, as in JavaScript.
pub(super) fn parse(parser: &mut Parser<'_>) -> ParseResult<(Expr, usize)> {
    parser.expect(&Token::LeftBrace, "object literal")?;
    let mut properties = Vec::new();
    let mut depth = 0;
    while !parser.consume(&Token::RightBrace) {
        let (property, property_depth) = property(parser)?;
        properties.push(property);
        depth = depth.max(property_depth);
        if !parser.consume(&Token::Comma) {
            parser.expect(&Token::RightBrace, "object literal")?;
            break;
        }
    }
    let depth = parser.node_depth(depth + 1, "object literal")?;
    Ok((Expr::Object(properties), depth))
}

/// Parses one entry: `key: value`, shorthand `name`, method `key() {}`,
/// accessor `get key() {}` / `set key(v) {}`, or spread `...value`.
fn property(parser: &mut Parser<'_>) -> ParseResult<(ObjectProperty, usize)> {
    if parser.consume(&Token::Ellipsis) {
        let (value, depth) = parser.parse_expression_with_depth(0)?;
        return Ok((
            ObjectProperty {
                key: PropertyKey::Spread,
                value,
                kind: ObjectPropertyKind::Value,
            },
            depth,
        ));
    }
    let is_word = |parser: &Parser<'_>, word: &str| matches!(parser.peek(), Some(Token::Identifier(name)) if name == word);
    // A modifier word followed by one of these is itself the property name.
    let ends_name = |token: Option<&Token>| {
        matches!(
            token,
            Some(
                Token::Colon | Token::LeftParen | Token::Comma | Token::RightBrace | Token::Assign
            ) | None
        )
    };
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
    if flags.is_coroutine() {
        let (key, key_depth) = key(parser)?;
        let value = super::super::statements::parse_method_function(parser, flags)?;
        let kind = ObjectPropertyKind::Value;
        return Ok((ObjectProperty { key, value, kind }, key_depth.max(1)));
    }
    if let Some(Token::Identifier(name)) = parser.peek() {
        let name = name.clone();
        parser.advance();
        if matches!(parser.peek(), Some(Token::Comma | Token::RightBrace)) {
            let property = ObjectProperty {
                key: PropertyKey::Named(name.clone()),
                value: Expr::Identifier(name),
                kind: ObjectPropertyKind::Value,
            };
            return Ok((property, 1));
        }
        // `{ name = default }` is only valid as a destructuring assignment
        // target; it is kept as an assignment for the pattern conversion.
        if parser.consume(&Token::Assign) {
            let (default, depth) = parser.parse_expression_with_depth(0)?;
            let property = ObjectProperty {
                key: PropertyKey::Named(name.clone()),
                value: Expr::Assign {
                    name,
                    value: Box::new(default),
                },
                kind: ObjectPropertyKind::Value,
            };
            return Ok((property, depth + 1));
        }
        let accessor = match name.as_str() {
            "get" => Some(ObjectPropertyKind::Getter),
            "set" => Some(ObjectPropertyKind::Setter),
            _ => None,
        };
        // `get`/`set` followed by another key starts an accessor; followed
        // by `:` or `(` it is an ordinary key named `get` or `set`.
        if let Some(kind) = accessor
            && !matches!(parser.peek(), Some(Token::Colon | Token::LeftParen))
        {
            let (key, key_depth) = key(parser)?;
            let value =
                super::super::statements::parse_method_function(parser, FunctionFlags::default())?;
            return Ok((ObjectProperty { key, value, kind }, key_depth.max(1)));
        }
        return value(parser, PropertyKey::Named(name), 0);
    }
    let (key, key_depth) = key(parser)?;
    value(parser, key, key_depth)
}

/// Parses a property key: a name (keywords allowed), string, number, or
/// `[computed]` expression.
fn key(parser: &mut Parser<'_>) -> ParseResult<(PropertyKey, usize)> {
    Ok(match parser.peek() {
        Some(Token::String(text)) => {
            let key = PropertyKey::Named(text.clone());
            parser.advance();
            (key, 0)
        }
        Some(Token::Number(number)) => {
            let key = PropertyKey::Named(number_to_string(*number));
            parser.advance();
            (key, 0)
        }
        Some(Token::LeftBracket) => {
            parser.advance();
            let (key, key_depth) = parser.parse_expression_with_depth(0)?;
            parser.expect(&Token::RightBracket, "computed property key")?;
            (PropertyKey::Computed(Box::new(key)), key_depth)
        }
        _ => (
            PropertyKey::Named(super::call::property_name(parser, "object literal")?),
            0,
        ),
    })
}

/// Parses the `: value` or method `(params) { body }` part of an entry whose
/// key has been read.
fn value(
    parser: &mut Parser<'_>,
    key: PropertyKey,
    key_depth: usize,
) -> ParseResult<(ObjectProperty, usize)> {
    let kind = ObjectPropertyKind::Value;
    if parser.peek() == Some(&Token::LeftParen) {
        let value =
            super::super::statements::parse_method_function(parser, FunctionFlags::default())?;
        return Ok((ObjectProperty { key, value, kind }, key_depth.max(1)));
    }
    parser.expect(&Token::Colon, "object literal")?;
    let (value, value_depth) = parser.parse_expression_with_depth(0)?;
    Ok((
        ObjectProperty { key, value, kind },
        key_depth.max(value_depth),
    ))
}
