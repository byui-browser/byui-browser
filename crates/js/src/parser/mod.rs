//! Parsing for the supported JavaScript statement and expression subset.

use crate::ast::{Expr, Program};
use crate::lexer::Token;
use crate::stack::with_engine_stack;
use std::borrow::Cow;
use std::fmt;

mod expressions;
mod patterns;
mod statements;

/// A syntax error with token location and grammar context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    /// Zero-based token index; the token count denotes end of input.
    pub token_index: usize,
    /// Human-readable description of the expected syntax.
    pub message: String,
    /// Grammar construct being parsed when the error occurred.
    pub context: &'static str,
    /// Debug representation of the offending token, or `None` at end of input.
    pub found: Option<String>,
    /// UTF-8 byte offset, populated by the source-level [`crate::parse`] API.
    pub offset: Option<usize>,
    /// One-based source line, populated by [`crate::parse`].
    pub line: Option<usize>,
    /// One-based character column, populated by [`crate::parse`].
    pub column: Option<usize>,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} in {} at token {}",
            self.message, self.context, self.token_index
        )?;
        if let (Some(line), Some(column)) = (self.line, self.column) {
            write!(f, " (line {line}, column {column})")?;
        }
        write!(
            f,
            "; found {}",
            self.found.as_deref().unwrap_or("end of input")
        )
    }
}

impl std::error::Error for ParseError {}

type ParseResult<T> = Result<T, ParseError>;

/// Parses a complete token stream into an owned program AST.
///
/// Regular expressions must be supplied as [`Token::RegExp`]. Use
/// [`crate::parse`] for source text so the parser can distinguish `/` as a
/// regular-expression delimiter from division.
///
/// Simple statements accept an explicit `;`, or an automatic semicolon at a
/// line terminator, before `}`, or at end of input. A line terminator directly
/// after `return` produces an empty return. Trailing commas in calls are
/// unsupported; object literals and parameter lists allow a trailing comma.
/// A `{` at the start of a statement opens a block, as in JavaScript, so wrap
/// an object literal statement in parentheses: `({ a: 1 })`.
/// `throw` must have its operand on the same line. `try` needs a `catch`
/// clause (with an optional binding or destructuring pattern) or a `finally`
/// block. `break` and `continue` must sit in a loop (or, for `break`, a
/// `switch` or labeled statement) of the same function; a label must name an
/// enclosing statement. Returns outside functions, constants without
/// initializers, duplicate simple parameter names, and `let`/`const`/
/// `function` declarations used directly as an `if`, `else`, or `while` body
/// are rejected.
///
/// Default, rest, and destructuring parameters, destructuring `for` heads, and
/// destructuring `catch` parameters are lowered to plain names plus
/// statements; see [`crate::ast::Expr::FunctionExpression`]. `await` is an
/// operator only inside async functions and `yield` only inside generators.
///
/// To bound stack usage, nesting beyond 128 recursive grammar levels and any
/// expression tree deeper than 512 nodes (including long left-associative
/// chains such as `1 + 1 + ...`) return an error.
pub fn parse_program(tokens: &[Token]) -> ParseResult<Program> {
    parse_program_with_line_terminators(tokens, &[])
}

/// Parses a token stream while applying line-terminator-sensitive grammar
/// rules. `line_terminators_before` contains one flag per token and is
/// intended for the source-level parser, which obtains the flags from token
/// spans. The token-level API remains whitespace-agnostic for compatibility.
pub(crate) fn parse_program_with_line_terminators(
    tokens: &[Token],
    line_terminators_before: &[bool],
) -> ParseResult<Program> {
    with_engine_stack(|| {
        let mut parser = Parser::new(tokens, line_terminators_before);
        let mut body = Vec::new();
        while parser.peek().is_some() {
            body.push(parser.parse_statement()?);
        }
        Ok(Program { body })
    })
}

/// Parses one complete expression into an owned AST.
///
/// Uses the same expression grammar and nesting bound as [`parse_program`].
/// Trailing tokens, including semicolons, are rejected. Errors include a token
/// index; source positions are supplied by the program-level [`crate::parse`].
pub fn parse(tokens: &[Token]) -> ParseResult<Expr> {
    with_engine_stack(|| {
        let mut parser = Parser::new(tokens, &[]);
        let expression = parser.parse_sequence()?;
        if parser.peek().is_some() {
            return Err(parser.error("Unexpected token after expression", "expression"));
        }
        Ok(expression)
    })
}

/// Maximum number of recursive grammar levels.
const MAX_NESTING: usize = 128;

/// Maximum depth of one expression tree. Recursion depth alone does not bound
/// this, because binary chains and call suffixes are built in loops.
const MAX_EXPRESSION_DEPTH: usize = 512;

const NESTING_ERROR: &str = "Maximum parser nesting exceeded";

struct Parser<'tokens> {
    tokens: Cow<'tokens, [Token]>,
    source: Option<&'tokens str>,
    offsets: Vec<usize>,
    position: usize,
    depth: usize,
    function_depth: usize,
    /// For each `while` loop being parsed, the `function_depth` it sits at.
    /// `break` and `continue` are valid only when the innermost loop belongs
    /// to the function being parsed.
    loops: Vec<usize>,
    /// For each breakable non-loop statement being parsed, its function depth.
    breakables: Vec<usize>,
    /// Active labels as `(name, loop_target, function_depth)`.
    labels: Vec<(String, bool, usize)>,
    /// Nonzero while parsing a class method body, where `super` is valid.
    method_depth: usize,
    /// Whether the innermost function is `async`, making `await` an operator.
    in_async: bool,
    /// Whether the innermost function is a generator, making `yield` an
    /// operator.
    in_generator: bool,
    line_terminators_before: Cow<'tokens, [bool]>,
}

impl<'tokens> Parser<'tokens> {
    fn new(tokens: &'tokens [Token], line_terminators_before: &'tokens [bool]) -> Self {
        Self {
            tokens: Cow::Borrowed(tokens),
            source: None,
            offsets: Vec::new(),
            position: 0,
            depth: 0,
            function_depth: 0,
            loops: Vec::new(),
            breakables: Vec::new(),
            labels: Vec::new(),
            method_depth: 0,
            in_async: false,
            in_generator: false,
            line_terminators_before: Cow::Borrowed(line_terminators_before),
        }
    }

    /// The source position of the current token, when parsing source text.
    fn source_position(&self) -> crate::ast::Position {
        self.offsets
            .get(self.position)
            .map_or(crate::ast::Position::UNKNOWN, |offset| {
                crate::ast::Position::at(*offset)
            })
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.position)
    }

    fn peek_at(&self, offset: usize) -> Option<&Token> {
        self.tokens.get(self.position + offset)
    }

    fn advance(&mut self) -> Option<&Token> {
        let token = self.tokens.get(self.position);
        self.position += usize::from(token.is_some());
        token
    }

    fn error(&self, message: impl Into<String>, context: &'static str) -> ParseError {
        ParseError {
            token_index: self.position,
            message: message.into(),
            context,
            found: self.peek().map(|token| format!("{token:?}")),
            offset: self.offsets.get(self.position).copied(),
            line: None,
            column: None,
        }
    }

    fn consume(&mut self, token: &Token) -> bool {
        if self.peek() == Some(token) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, token: &Token, context: &'static str) -> ParseResult<()> {
        if self.consume(token) {
            Ok(())
        } else {
            Err(self.error(format!("Expected {token:?}"), context))
        }
    }

    fn identifier(&mut self, context: &'static str) -> ParseResult<String> {
        match self.peek() {
            Some(Token::Identifier(name)) => {
                let name = name.clone();
                self.advance();
                Ok(name)
            }
            _ => Err(self.error("Expected an identifier", context)),
        }
    }

    fn nested<T>(
        &mut self,
        context: &'static str,
        parse: impl FnOnce(&mut Self) -> ParseResult<T>,
    ) -> ParseResult<T> {
        if self.depth >= MAX_NESTING {
            log::warn!("parser nesting limit of {MAX_NESTING} reached in {context}");
            return Err(self.error(NESTING_ERROR, context));
        }
        self.depth += 1;
        let result = parse(self);
        self.depth -= 1;
        result
    }

    fn parse_expression(&mut self, minimum_precedence: u8) -> ParseResult<Expr> {
        self.parse_expression_with_depth(minimum_precedence)
            .map(|(expression, _)| expression)
    }

    /// Parses an expression and reports the depth of its tree.
    fn parse_expression_with_depth(
        &mut self,
        minimum_precedence: u8,
    ) -> ParseResult<(Expr, usize)> {
        self.nested("expression", |parser| {
            expressions::parse(parser, minimum_precedence)
        })
    }

    /// Parses a full expression, including the comma operator.
    ///
    /// Call arguments, array elements, object values, and declaration
    /// initializers use [`Parser::parse_expression`] instead, because a comma
    /// separates them.
    fn parse_sequence(&mut self) -> ParseResult<Expr> {
        self.parse_sequence_with_depth()
            .map(|(expression, _)| expression)
    }

    /// Like [`Parser::parse_sequence`], also reporting the tree depth.
    fn parse_sequence_with_depth(&mut self) -> ParseResult<(Expr, usize)> {
        let (first, mut depth) = self.parse_expression_with_depth(0)?;
        if self.peek() != Some(&Token::Comma) {
            return Ok((first, depth));
        }
        let mut operands = vec![first];
        while self.consume(&Token::Comma) {
            let (operand, operand_depth) = self.parse_expression_with_depth(0)?;
            depth = depth.max(operand_depth);
            operands.push(operand);
        }
        let depth = self.node_depth(depth + 1, "comma expression")?;
        Ok((Expr::Sequence(operands), depth))
    }

    /// Validates the depth of a node about to be built from its children.
    fn node_depth(&self, depth: usize, context: &'static str) -> ParseResult<usize> {
        if depth > MAX_EXPRESSION_DEPTH {
            log::warn!("expression depth limit of {MAX_EXPRESSION_DEPTH} reached in {context}");
            Err(self.error(NESTING_ERROR, context))
        } else {
            Ok(depth)
        }
    }

    fn parse_statement(&mut self) -> ParseResult<crate::ast::Statement> {
        self.nested("statement", statements::parse)
    }

    fn terminator(&mut self, context: &'static str) -> ParseResult<()> {
        if self.consume(&Token::Semicolon)
            || self.line_terminator_before_current()
            || matches!(self.peek(), None | Some(Token::RightBrace))
        {
            Ok(())
        } else {
            Err(self.error("Expected a semicolon", context))
        }
    }

    fn line_terminator_before_current(&self) -> bool {
        self.line_terminators_before
            .get(self.position)
            .copied()
            .unwrap_or(false)
    }

    fn push_label(&mut self, name: String, loop_target: bool) -> ParseResult<()> {
        if self
            .labels
            .iter()
            .any(|(active, _, depth)| active == &name && *depth == self.function_depth)
        {
            return Err(self.error("Duplicate label", "labeled statement"));
        }
        self.labels.push((name, loop_target, self.function_depth));
        Ok(())
    }

    fn pop_label(&mut self) {
        self.labels.pop();
    }

    pub(super) fn labeled_target(&self, name: &str, require_loop: bool) -> bool {
        self.labels.iter().rev().any(|(label, loop_target, depth)| {
            label == name && *depth == self.function_depth && (!require_loop || *loop_target)
        })
    }
}

/// Parses source with the parser selecting the regular-expression lexical goal.
pub(crate) fn parse_source(source: &str) -> ParseResult<Program> {
    with_engine_stack(|| {
        let mut parser = Parser::new(&[], &[]);
        parser.source = Some(source);
        parser.retokenize(0);
        let mut body = Vec::new();
        while parser.peek().is_some() {
            body.push(parser.parse_statement()?);
        }
        Ok(Program { body })
    })
}

impl Parser<'_> {
    // Re-scan after a regex delimiter: the context-free lexer may have treated
    // quotes, comment markers, or braces inside the pattern as JS syntax.
    fn retokenize(&mut self, start: usize) {
        let source = self.source.expect("source parser");
        if self.offsets.len() != self.tokens.len()
            || self.line_terminators_before.len() != self.tokens.len()
        {
            // Tokens supplied without spans cannot be kept.
            self.tokens.to_mut().truncate(self.position);
            self.offsets.truncate(self.position);
            self.line_terminators_before
                .to_mut()
                .truncate(self.position);
        }
        // Tokens already lexed past the regex can be kept from the first one
        // the new scan reaches: lexing from a token boundary does not depend
        // on what came before.
        let stale = self.position.min(self.offsets.len());
        let old_offsets = &self.offsets[stale..];
        let (entries, resync) = crate::lexer::tokenize_spanned_until(&source[start..], &|offset| {
            old_offsets.binary_search(&(start + offset)).is_ok()
        });
        let keep_from = resync.map(|offset| {
            stale
                + old_offsets
                    .binary_search(&(start + offset))
                    .expect("resync offset is an old token start")
        });
        let mut tokens = Vec::with_capacity(entries.len());
        let mut offsets = Vec::with_capacity(entries.len());
        let mut breaks = Vec::with_capacity(entries.len());
        let mut previous_end = start;
        for entry in entries {
            let offset = start + entry.start;
            offsets.push(offset);
            breaks.push(has_line_terminator(&source[previous_end..offset]));
            previous_end = start + entry.end;
            tokens.push(entry.token);
        }
        let keep = keep_from.unwrap_or(self.offsets.len());
        let position = self.position;
        if let Some(keep) = keep_from
            && keep < self.offsets.len()
        {
            let offset = self.offsets[keep];
            self.line_terminators_before.to_mut()[keep] =
                has_line_terminator(&source[previous_end..offset]);
        }
        self.tokens.to_mut().splice(position..keep, tokens);
        self.offsets.splice(position..keep, offsets);
        self.line_terminators_before
            .to_mut()
            .splice(position..keep, breaks);
    }

    /// Replaces the regular expression literal at the current position,
    /// which the lexer guessed, with the `/` or `/=` operator it starts with,
    /// and re-lexes what follows.
    fn relex_as_division(&mut self) {
        let source = self.source.expect("source parser");
        let start = self.offsets[self.position];
        let (token, width) = if source[start + 1..].starts_with('=') {
            (Token::SlashAssign, 2)
        } else {
            (Token::Divide, 1)
        };
        self.tokens.to_mut()[self.position] = token;
        self.position += 1;
        self.retokenize(start + width);
        self.position -= 1;
    }

    fn parse_regexp(&mut self) -> ParseResult<(Expr, usize)> {
        let (pattern, flags, end) = match self.peek() {
            Some(Token::RegExp { pattern, flags }) => (pattern.clone(), flags.clone(), None),
            _ => {
                let source = self.source.ok_or_else(|| {
                    self.error(
                        "Regular expression literals require source-level parsing",
                        "regular expression literal",
                    )
                })?;
                let start = self.offsets[self.position];
                let (pattern, flags, end) = crate::lexer::regexp_literal(source, start)
                    .map_err(|message| self.error(message, "regular expression literal"))?;
                (pattern, flags, Some(end))
            }
        };
        crate::runtime::regexp::validate(&pattern, &flags)
            .map_err(|message| self.error(message, "regular expression literal"))?;
        if let Some(end) = end {
            self.tokens.to_mut()[self.position] = Token::RegExp {
                pattern: pattern.clone(),
                flags: flags.clone(),
            };
            self.position += 1;
            self.retokenize(end);
        } else {
            self.advance();
        }
        Ok((Expr::RegExp { pattern, flags }, 1))
    }
}

/// Whether `text` contains an ECMAScript line terminator.
fn has_line_terminator(text: &str) -> bool {
    text.chars()
        .any(|ch| matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
}
