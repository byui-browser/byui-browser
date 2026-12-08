//! Lexical analysis: converts source text into [`Token`]s with byte spans.

use std::iter::Peekable;
use std::str::CharIndices;

type Chars<'source> = Peekable<CharIndices<'source>>;

/// A token produced by the JavaScript lexer.
#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    /// Numeric literal parsed as a 64-bit float.
    Number(f64),
    /// String literal after supported escapes have been decoded.
    String(String),
    /// Owned pattern and flags of a contextually scanned regular expression.
    /// Source-level parsing distinguishes this from division; callers of the
    /// token-level parser may supply this token explicitly.
    RegExp {
        /// Pattern text without the slash delimiters; escapes are preserved.
        pattern: String,
        /// Flags as written, validated by the parser.
        flags: String,
    },
    /// Identifier that is not a reserved keyword, with any `\u` escapes
    /// decoded, so `caf\u{E9}` and `café` are both `Identifier("café")`.
    Identifier(String),
    /// Keyword spelled with at least one `\u` escape, such as `\u0069f`,
    /// holding the decoded keyword text (`"if"`).
    ///
    /// ECMAScript forbids escaped keywords everywhere except where any
    /// `IdentifierName` is allowed, so the parser accepts this token only as a
    /// property name after `.` and reports a syntax error anywhere else. This
    /// keeps `var \u0069f = 1` from declaring a variable named `if`.
    EscapedKeyword(String),
    /// `+` operator.
    Plus,
    /// `-` operator.
    Subtract,
    /// `*` operator.
    Multiply,
    /// `/` operator.
    Divide,
    /// `%` operator.
    Remainder,
    /// `let` keyword.
    Let,
    /// `var` keyword.
    Var,
    /// `const` keyword.
    Const,
    /// `if` keyword.
    If,
    /// `else` keyword.
    Else,
    /// `while` keyword.
    While,
    /// `do` keyword.
    Do,
    /// `for` keyword.
    For,
    /// `function` keyword.
    Function,
    /// `return` keyword.
    Return,
    /// `throw` keyword.
    Throw,
    /// `try` keyword.
    Try,
    /// `catch` keyword.
    Catch,
    /// `finally` keyword.
    Finally,
    /// `break` keyword.
    Break,
    /// `continue` keyword.
    Continue,
    /// `switch` keyword.
    Switch,
    /// `case` keyword.
    Case,
    /// `default` keyword.
    Default,
    /// `class` keyword.
    Class,
    /// `extends` keyword.
    Extends,
    /// `new` keyword.
    New,
    /// `this` keyword.
    This,
    /// `super` keyword.
    Super,
    /// `true` literal.
    True,
    /// `false` literal.
    False,
    /// `null` literal.
    Null,
    /// `undefined` literal (included as a Sprint 2 convenience).
    Undefined,
    /// `=` assignment operator.
    Assign,
    /// `=>` arrow function separator.
    Arrow,
    /// `==` equality operator.
    EqualEqual,
    /// `===` strict equality operator.
    StrictEqual,
    /// `!=` inequality operator.
    BangEqual,
    /// `!==` strict inequality operator.
    StrictBangEqual,
    /// `<` comparison operator.
    LessThan,
    /// `<=` comparison operator.
    LessEqual,
    /// `>` comparison operator.
    GreaterThan,
    /// `>=` comparison operator.
    GreaterEqual,
    /// `!` unary negation operator.
    Bang,
    /// `&&` logical AND operator.
    AndAnd,
    /// `||` logical OR operator.
    OrOr,
    /// `&` bitwise AND operator.
    BitAnd,
    /// `|` bitwise OR operator.
    BitOr,
    /// `^` bitwise XOR operator.
    BitXor,
    /// `~` bitwise NOT operator.
    BitNot,
    /// `<<` left shift operator.
    ShiftLeft,
    /// `>>` sign-propagating right shift operator.
    ShiftRight,
    /// `>>>` zero-fill right shift operator.
    UnsignedShiftRight,
    /// `;` statement terminator.
    Semicolon,
    /// `(` delimiter.
    LeftParen,
    /// `)` delimiter.
    RightParen,
    /// `{` block opener.
    LeftBrace,
    /// `}` block closer.
    RightBrace,
    /// `,` separator.
    Comma,
    /// `:` separator between an object literal's key and value.
    Colon,
    /// `.` member access operator.
    Dot,
    /// `[` computed member access opener.
    LeftBracket,
    /// `]` computed member access closer.
    RightBracket,
    /// `typeof` keyword.
    Typeof,
    /// `void` keyword.
    Void,
    /// `delete` keyword.
    Delete,
    /// `in` keyword.
    In,
    /// `of`. The lexer never produces this token: `of` is a contextual
    /// keyword, so it is lexed as [`Token::Identifier`] and the `for`/`of`
    /// parser recognizes it by name. The variant remains for callers that
    /// build token streams by hand.
    Of,
    /// `instanceof` keyword.
    InstanceOf,
    /// `?` conditional operator.
    Question,
    /// `?.` optional chaining operator. `?.` directly before a digit lexes
    /// as `?` followed by a number, so `a?.5:1` stays a conditional.
    QuestionDot,
    /// `??` nullish coalescing operator.
    NullishCoalesce,
    /// `??=` nullish assignment operator.
    NullishAssign,
    /// `++` increment operator.
    Increment,
    /// `--` decrement operator.
    Decrement,
    /// `**` exponentiation operator.
    StarStar,
    /// `+=` compound assignment.
    PlusAssign,
    /// `-=` compound assignment.
    MinusAssign,
    /// `*=` compound assignment.
    StarAssign,
    /// `/=` compound assignment. Where an expression may start, the parser
    /// reports it, like `/`, as an unsupported regular-expression literal.
    SlashAssign,
    /// `%=` compound assignment.
    PercentAssign,
    /// `**=` compound assignment.
    StarStarAssign,
    /// `<<=` compound assignment.
    ShiftLeftAssign,
    /// `>>=` compound assignment.
    ShiftRightAssign,
    /// `>>>=` compound assignment.
    UnsignedShiftRightAssign,
    /// `&=` compound assignment.
    BitAndAssign,
    /// `|=` compound assignment.
    BitOrAssign,
    /// `^=` compound assignment.
    BitXorAssign,
    /// `&&=` logical assignment.
    AndAssign,
    /// `||=` logical assignment.
    OrAssign,
    /// `...` spread operator.
    Ellipsis,
    /// Template literal with its decoded text and substitutions.
    ///
    /// `quasis` has one more entry than `expressions`. Each substitution is
    /// the token stream between `${` and its matching `}`; the parser parses
    /// it as an expression. A template that is never closed, or that has a
    /// bad escape, is a [`Token::Invalid`] instead.
    Template {
        /// Decoded text before, between, and after the substitutions. Line
        /// terminators are normalized to `\n`.
        quasis: Vec<String>,
        /// Tokens of each `${...}` substitution, without the delimiters.
        expressions: Vec<Vec<Token>>,
        /// Original source for each substitution, used for contextual regex
        /// parsing. Empty for token streams assembled without source text.
        sources: Vec<String>,
        /// Raw source text of each quasi, with escapes undecoded and line
        /// terminators normalized to `\n`, as tagged templates receive it in
        /// `strings.raw`. Has the same length as `quasis`.
        raws: Vec<String>,
    },
    /// A private name such as `#count`, used for private class members.
    /// Holds the name without the `#`.
    PrivateName(String),
    /// Unrecognized source character. Kept in the stream so callers can
    /// report unsupported syntax without the lexer silently dropping it.
    Unknown(char),
    /// Malformed number, string, or comment, with a human-readable reason.
    Invalid(String),
}

/// A token and its UTF-8 byte range in the original source.
#[derive(Debug, Clone, PartialEq)]
pub struct SpannedToken {
    /// The lexical token owned by this entry.
    pub token: Token,
    /// Inclusive byte offset of the token's first character.
    pub start: usize,
    /// Exclusive byte offset after the token's last character.
    pub end: usize,
}

/// Converts source text into tokens.
///
/// Whitespace and line terminators follow the ECMAScript definitions, and
/// `//` line comments and `/* */` block comments are skipped. An unterminated
/// block comment produces [`Token::Invalid`].
///
/// Operators are scanned longest-match first, so `a+++b` is `a ++ + b` and
/// `>>>=` is one token. `?.` is [`Token::QuestionDot`] unless a digit follows,
/// which keeps `a?.5:1` a conditional.
///
/// A template literal is one [`Token::Template`]: its text uses the string
/// escapes below, may span lines, and each `${...}` substitution is
/// tokenized recursively (up to 32 levels deep) and kept inside the token. A
/// template that is not closed produces [`Token::Invalid`].
///
/// Numbers support decimal, `0x` hexadecimal, `0o` octal, and `0b` binary
/// literals with `_` numeric separators, producing IEEE 754 doubles. A BigInt
/// suffix (`10n`) is accepted but the literal becomes the equivalent
/// [`Token::Number`]: the engine has no BigInt type, so large BigInt literals
/// lose precision and `typeof 10n` is `"number"`.
///
/// Strings may use single or double quotes. Supported escapes are `\n`, `\r`,
/// `\t`, `\b`, `\f`, `\v`, `\0` (when not followed by a digit), `\xHH`,
/// `\uHHHH`, `\u{H...}`, line continuations, and identity escapes such as
/// `\'` or `\q`. Surrogate-pair `\u` escapes are combined into one character.
///
/// String literals also accept the legacy octal escapes `\1` through
/// `\377` and the identity escapes `\8` and `\9`; template literals reject
/// them. Rust strings cannot hold unpaired surrogates, so a lone
/// surrogate escape such as `\ud802` decodes to U+FFFD REPLACEMENT CHARACTER. These, malformed hexadecimal escapes, raw line breaks
/// in strings, unterminated strings, and malformed numeric literals produce
/// [`Token::Invalid`]. Other unsupported characters produce
/// [`Token::Unknown`]. This lexer intentionally returns tokens rather than
/// failing fast, so callers can inspect all input.
///
/// Identifiers follow ECMAScript `IdentifierName`: they start with a Unicode
/// `ID_Start` character, `$`, or `_`, and continue with `ID_Continue`
/// characters, `$`, U+200C (ZWNJ), or U+200D (ZWJ). Any of these characters
/// may be written as a `\uHHHH` or `\u{H...}` escape, which is decoded, so an
/// escaped and an unescaped spelling name the same binding. A malformed
/// escape, a non-`\u` escape, or an escape whose character is not allowed at
/// its position makes the whole identifier one [`Token::Invalid`]. Keywords
/// written with escapes produce [`Token::EscapedKeyword`]. A raw character
/// that cannot start an identifier still produces [`Token::Unknown`].
///
/// Limitations: identifiers are not Unicode-normalized, so precomposed `é`
/// and `e` followed by a combining acute accent are different names, and no
/// confusable-character policy is applied. Character classes come from
/// Unicode `XID_Start`/`XID_Continue`, which omit a few dozen compatibility
/// characters that `ID_Start`/`ID_Continue` include (such as U+309B and
/// U+FF9E), so those are rejected. Escapes cannot encode surrogates, matching
/// ECMAScript, which never allows surrogates in identifiers.
pub fn tokenize(input: &str) -> Vec<Token> {
    tokenize_spanned(input)
        .into_iter()
        .map(|entry| entry.token)
        .collect()
}

/// Tokenizes source while retaining UTF-8 byte ranges for diagnostics.
///
/// Uses the same lexical rules and error tokens as [`tokenize`].
pub fn tokenize_spanned(input: &str) -> Vec<SpannedToken> {
    let mut chars = input.char_indices().peekable();
    let (tokens, _) = scan_tokens(input, &mut chars, 0, false, false, None);

    log::debug!(
        "tokenized {} bytes into {} tokens",
        input.len(),
        tokens.len()
    );
    if log::log_enabled!(log::Level::Trace) {
        for entry in &tokens {
            log::trace!("token {:?} at {}..{}", entry.token, entry.start, entry.end);
        }
    }
    tokens
}

/// Tokenizes `input` until a token would start at an offset for which
/// `stop` returns `true`. A `/` where the previous tokens suggest an operand
/// is scanned as a regular expression literal; the parser corrects the
/// guess when it expected an operator instead. Returns the tokens and that offset, or `None` when
/// the end of input was reached first.
///
/// Lexing is context-free outside template substitutions, so a caller that
/// already holds tokens starting at the returned offset can keep them.
pub(crate) fn tokenize_spanned_until(
    input: &str,
    stop: &dyn Fn(usize) -> bool,
) -> (Vec<SpannedToken>, Option<usize>) {
    let mut chars = input.char_indices().peekable();
    let (tokens, stopped) = scan_tokens(input, &mut chars, 0, false, true, Some(stop));
    let offset = stopped.then(|| chars.peek().map_or(input.len(), |(index, _)| *index));
    (tokens, offset)
}

/// How deeply template literals may nest inside `${}` substitutions.
const MAX_TEMPLATE_NESTING: usize = 32;

/// Scans tokens until the end of input or, with `in_substitution`, until the
/// `}` that closes a template substitution. Returns the tokens and whether
/// that closing brace was found (always `false` outside a substitution).
fn scan_tokens(
    input: &str,
    chars: &mut Chars<'_>,
    nesting: usize,
    in_substitution: bool,
    regex_goal: bool,
    stop: Option<&dyn Fn(usize) -> bool>,
) -> (Vec<SpannedToken>, bool) {
    let mut tokens = Vec::new();
    let mut brace_depth = 0usize;

    while let Some((start, ch)) = chars.peek().copied() {
        if is_js_whitespace(ch) {
            chars.next();
            continue;
        }
        if stop.is_some_and(|stop| stop(start)) {
            return (tokens, true);
        }

        if in_substitution && ch == '}' && brace_depth == 0 {
            chars.next();
            return (tokens, true);
        }

        if ch == '/' {
            match chars.clone().nth(1).map(|(_, next)| next) {
                Some('/') => {
                    skip_line_comment(chars);
                    continue;
                }
                Some('*') => {
                    if !skip_block_comment(chars) {
                        tokens.push(SpannedToken {
                            token: Token::Invalid("unterminated block comment".into()),
                            start,
                            end: input.len(),
                        });
                    }
                    continue;
                }
                _ => {}
            }
        }

        let token = if regex_goal && ch == '/' && template_operand_expected(&tokens) {
            match regexp_literal(input, start) {
                Ok((pattern, flags, end)) => {
                    while chars.peek().is_some_and(|(offset, _)| *offset < end) {
                        chars.next();
                    }
                    Token::RegExp { pattern, flags }
                }
                Err(message) => {
                    chars.next();
                    Token::Invalid(message.into())
                }
            }
        } else if ch.is_ascii_digit()
            || (ch == '.'
                && chars
                    .clone()
                    .nth(1)
                    .is_some_and(|(_, next)| next.is_ascii_digit()))
        {
            scan_number(input, chars)
        } else if ch == '\'' || ch == '"' {
            scan_string(chars, ch)
        } else if ch == '`' {
            scan_template(input, chars, nesting)
        } else if is_identifier_start(ch) || ch == '\\' {
            scan_identifier(chars)
        } else if ch == '#' && start == 0 && input.starts_with("#!") {
            skip_line_comment(chars);
            continue;
        } else if ch == '#'
            && chars
                .clone()
                .nth(1)
                .is_some_and(|(_, next)| is_identifier_start(next) || next == '\\')
        {
            chars.next();
            match scan_identifier(chars) {
                Token::Identifier(name) | Token::EscapedKeyword(name) => Token::PrivateName(name),
                other => private_keyword_name(other),
            }
        } else {
            chars.next();
            scan_punctuator(chars, ch)
        };
        match token {
            Token::LeftBrace => brace_depth += 1,
            Token::RightBrace => brace_depth = brace_depth.saturating_sub(1),
            _ => {}
        }
        let end = chars.peek().map_or(input.len(), |(index, _)| *index);
        tokens.push(SpannedToken { token, start, end });
    }
    (tokens, false)
}

/// Scans an operator or delimiter whose first character `ch` was consumed,
/// taking the longest match.
fn scan_punctuator(chars: &mut Chars<'_>, ch: char) -> Token {
    match ch {
        '+' if take_if(chars, '+') => Token::Increment,
        '+' if take_if(chars, '=') => Token::PlusAssign,
        '+' => Token::Plus,
        '-' if take_if(chars, '-') => Token::Decrement,
        '-' if take_if(chars, '=') => Token::MinusAssign,
        '-' => Token::Subtract,
        '*' if take_if(chars, '*') => {
            if take_if(chars, '=') {
                Token::StarStarAssign
            } else {
                Token::StarStar
            }
        }
        '*' if take_if(chars, '=') => Token::StarAssign,
        '*' => Token::Multiply,
        '/' if take_if(chars, '=') => Token::SlashAssign,
        '/' => Token::Divide,
        '%' if take_if(chars, '=') => Token::PercentAssign,
        '%' => Token::Remainder,
        '=' if take_if(chars, '>') => Token::Arrow,
        '=' => match take_if(chars, '=') {
            true if take_if(chars, '=') => Token::StrictEqual,
            true => Token::EqualEqual,
            false => Token::Assign,
        },
        '!' => match take_if(chars, '=') {
            true if take_if(chars, '=') => Token::StrictBangEqual,
            true => Token::BangEqual,
            false => Token::Bang,
        },
        '<' if take_if(chars, '<') => {
            if take_if(chars, '=') {
                Token::ShiftLeftAssign
            } else {
                Token::ShiftLeft
            }
        }
        '<' if take_if(chars, '=') => Token::LessEqual,
        '<' => Token::LessThan,
        '>' if take_if(chars, '>') => {
            if take_if(chars, '>') {
                if take_if(chars, '=') {
                    Token::UnsignedShiftRightAssign
                } else {
                    Token::UnsignedShiftRight
                }
            } else if take_if(chars, '=') {
                Token::ShiftRightAssign
            } else {
                Token::ShiftRight
            }
        }
        '>' if take_if(chars, '=') => Token::GreaterEqual,
        '>' => Token::GreaterThan,
        '&' if take_if(chars, '&') => {
            if take_if(chars, '=') {
                Token::AndAssign
            } else {
                Token::AndAnd
            }
        }
        '&' if take_if(chars, '=') => Token::BitAndAssign,
        '&' => Token::BitAnd,
        '|' if take_if(chars, '|') => {
            if take_if(chars, '=') {
                Token::OrAssign
            } else {
                Token::OrOr
            }
        }
        '|' if take_if(chars, '=') => Token::BitOrAssign,
        '|' => Token::BitOr,
        '^' if take_if(chars, '=') => Token::BitXorAssign,
        '^' => Token::BitXor,
        '~' => Token::BitNot,
        '?' if take_if(chars, '?') => {
            if take_if(chars, '=') {
                Token::NullishAssign
            } else {
                Token::NullishCoalesce
            }
        }
        // `?.` followed by a digit is a conditional with a number, `a?.5:1`.
        '?' if chars.peek().is_some_and(|(_, next)| *next == '.')
            && !chars
                .clone()
                .nth(1)
                .is_some_and(|(_, after)| after.is_ascii_digit()) =>
        {
            chars.next();
            Token::QuestionDot
        }
        '?' => Token::Question,
        ';' => Token::Semicolon,
        '(' => Token::LeftParen,
        ')' => Token::RightParen,
        '{' => Token::LeftBrace,
        '}' => Token::RightBrace,
        ',' => Token::Comma,
        ':' => Token::Colon,
        '.' if chars.clone().next().is_some_and(|(_, next)| next == '.')
            && chars.clone().nth(1).is_some_and(|(_, next)| next == '.') =>
        {
            chars.next();
            chars.next();
            Token::Ellipsis
        }
        '.' => Token::Dot,
        '[' => Token::LeftBracket,
        ']' => Token::RightBracket,
        other => Token::Unknown(other),
    }
}

/// Scans a template literal starting at its opening backtick.
///
/// Each `${` starts a substitution that is tokenized recursively up to its
/// matching `}`. Escapes follow string literals, except that raw line breaks
/// are allowed and are normalized to `\n`.
fn scan_template(input: &str, chars: &mut Chars<'_>, nesting: usize) -> Token {
    chars.next(); // opening backtick
    if nesting >= MAX_TEMPLATE_NESTING {
        return Token::Invalid("template literals are nested too deeply".into());
    }
    let mut quasis = Vec::new();
    let mut expressions = Vec::new();
    let mut sources = Vec::new();
    let mut raws = Vec::new();
    let mut current = String::new();
    let mut error: Option<&'static str> = None;
    let mut raw_start = chars.peek().map_or(input.len(), |(index, _)| *index);
    let raw =
        |start: usize, end: usize| input[start..end].replace("\r\n", "\n").replace('\r', "\n");

    loop {
        let Some((index, ch)) = chars.next() else {
            return Token::Invalid("unterminated template literal".into());
        };
        match ch {
            '`' => {
                quasis.push(current);
                raws.push(raw(raw_start, index));
                return match error {
                    Some(message) => Token::Invalid(message.into()),
                    None => Token::Template {
                        quasis,
                        expressions,
                        sources,
                        raws,
                    },
                };
            }
            '$' if take_if(chars, '{') => {
                quasis.push(std::mem::take(&mut current));
                raws.push(raw(raw_start, index));
                let source_start = chars.peek().map_or(input.len(), |(index, _)| *index);
                let (inner, closed) = scan_tokens(input, chars, nesting + 1, true, true, None);
                if !closed {
                    return Token::Invalid("unterminated template literal".into());
                }
                let source_end = chars.peek().map_or(input.len(), |(index, _)| *index) - 1;
                sources.push(input[source_start..source_end].into());
                expressions.push(inner.into_iter().map(|entry| entry.token).collect());
                raw_start = source_end + 1;
            }
            '\r' => {
                take_if(chars, '\n');
                current.push('\n');
            }
            '\\' => match decode_escape(chars, false) {
                None => return Token::Invalid("unterminated template literal".into()),
                Some(Ok(Some(decoded))) => current.push(decoded),
                Some(Ok(None)) => {}
                Some(Err(message)) => {
                    error.get_or_insert(message);
                }
            },
            other => current.push(other),
        }
    }
}

/// Returns whether `ch` is ECMAScript `WhiteSpace` or a `LineTerminator`.
pub(crate) fn is_js_whitespace(ch: char) -> bool {
    matches!(
        ch,
        '\t' | '\u{000B}' | '\u{000C}' | ' ' | '\u{00A0}' | '\u{FEFF}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}'
    ) || is_line_terminator(ch)
}

fn is_line_terminator(ch: char) -> bool {
    matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// Skips a `//` comment up to, but not including, the next line terminator.
fn skip_line_comment(chars: &mut Chars<'_>) {
    while chars.next_if(|(_, ch)| !is_line_terminator(*ch)).is_some() {}
}

/// Skips a `/* */` comment, returning `false` if it is never closed.
fn skip_block_comment(chars: &mut Chars<'_>) -> bool {
    chars.next(); // '/'
    chars.next(); // '*'
    while let Some((_, ch)) = chars.next() {
        if ch == '*' && take_if(chars, '/') {
            return true;
        }
    }
    false
}

fn scan_number(input: &str, chars: &mut Chars<'_>) -> Token {
    let start = chars.peek().expect("number begins with a character").0;
    let mut prefix = chars.clone();
    prefix.next();
    let radix = match (input[start..].starts_with('0'), prefix.peek()) {
        (true, Some((_, 'x' | 'X'))) => Some(16),
        (true, Some((_, 'o' | 'O'))) => Some(8),
        (true, Some((_, 'b' | 'B'))) => Some(2),
        _ => None,
    };
    if let Some(radix) = radix {
        chars.next();
        chars.next();
        let mut digits = String::new();
        let mut malformed = false;
        let mut last_separator = true;
        while let Some((_, ch)) = chars.peek().copied() {
            if ch == '_' {
                malformed |= last_separator;
                last_separator = true;
                chars.next();
                continue;
            }
            if !ch.is_digit(radix) {
                break;
            }
            last_separator = false;
            digits.push(ch);
            chars.next();
        }
        malformed |= last_separator;
        // A BigInt suffix keeps the literal's numeric value; see `tokenize`.
        take_if(chars, 'n');
        if digits.is_empty()
            || malformed
            || chars
                .peek()
                .is_some_and(|(_, ch)| is_identifier_continue(*ch) || *ch == '\\')
        {
            while chars
                .peek()
                .is_some_and(|(_, ch)| is_identifier_continue(*ch) || *ch == '\\')
            {
                chars.next();
            }
            return Token::Invalid(match radix {
                16 => "malformed hexadecimal number".into(),
                _ => "malformed number".into(),
            });
        }
        let value = if radix == 16 {
            hexadecimal_value(&digits)
        } else {
            digits.chars().fold(0.0, |value: f64, digit| {
                value * f64::from(radix) + f64::from(digit.to_digit(radix).unwrap_or(0))
            })
        };
        return Token::Number(value);
    }
    let mut text = String::new();
    let mut seen_decimal = false;
    let mut seen_exponent = false;
    let mut exponent_needs_digit = false;
    let mut malformed = false;
    let mut previous_digit = false;

    while let Some((_, ch)) = chars.peek().copied() {
        if ch.is_ascii_digit() {
            text.push(ch);
            chars.next();
            exponent_needs_digit = false;
            previous_digit = true;
        } else if ch == '_' {
            // Numeric separators must sit between two digits.
            chars.next();
            let next_digit = chars.peek().is_some_and(|(_, next)| next.is_ascii_digit());
            malformed |= !previous_digit || !next_digit;
            previous_digit = false;
        } else if ch == '.' {
            text.push(ch);
            chars.next();
            if seen_decimal || seen_exponent {
                malformed = true;
            }
            seen_decimal = true;
            previous_digit = false;
        } else if (ch == 'e' || ch == 'E') && !seen_exponent {
            text.push(ch);
            chars.next();
            seen_exponent = true;
            exponent_needs_digit = true;
            previous_digit = false;
            if let Some((_, sign @ ('+' | '-'))) = chars.peek().copied() {
                chars.next();
                text.push(sign);
            }
        } else {
            break;
        }
    }
    // BigInt literal such as `10n`: lexed as the equivalent number.
    if !seen_decimal && !seen_exponent && chars.peek().is_some_and(|(_, ch)| *ch == 'n') {
        chars.next();
    }

    if malformed || exponent_needs_digit {
        Token::Invalid(format!("malformed number {text:?}"))
    } else {
        text.parse::<f64>().map_or_else(
            |_| Token::Invalid(format!("malformed number {text:?}")),
            Token::Number,
        )
    }
}

/// Recovers the name of a private name spelled like a keyword, such as
/// `#default`.
fn private_keyword_name(token: Token) -> Token {
    const KEYWORDS: [&str; 33] = [
        "let",
        "var",
        "const",
        "if",
        "else",
        "while",
        "do",
        "for",
        "function",
        "return",
        "throw",
        "try",
        "catch",
        "finally",
        "break",
        "continue",
        "switch",
        "case",
        "default",
        "class",
        "extends",
        "new",
        "this",
        "super",
        "true",
        "false",
        "null",
        "undefined",
        "typeof",
        "void",
        "delete",
        "in",
        "instanceof",
    ];
    KEYWORDS
        .iter()
        .find(|name| keyword(name).as_ref() == Some(&token))
        .map_or(token, |name| Token::PrivateName((*name).to_owned()))
}

// Keep the leading 53 bits plus guard/sticky bits, then round once to
// nearest, ties to even. Accumulating directly in f64 can double-round long
// literals. Values longer than 1024 significant bits necessarily overflow.
fn hexadecimal_value(digits: &str) -> f64 {
    let mut significand = 0_u64;
    let mut bits = 0_i32;
    let mut guard = false;
    let mut sticky = false;
    for digit in digits.bytes() {
        let digit = (digit as char).to_digit(16).expect("validated hex digit");
        for shift in (0..4).rev() {
            let bit = (digit >> shift) & 1;
            if bits == 0 && bit == 0 {
                continue;
            }
            bits += 1;
            if bits <= 53 {
                significand = (significand << 1) | u64::from(bit);
            } else if bits == 54 {
                guard = bit != 0;
            } else {
                sticky |= bit != 0;
            }
            if bits > 1024 {
                return f64::INFINITY;
            }
        }
    }
    if guard && (sticky || significand & 1 != 0) {
        significand += 1;
    }
    significand as f64 * 2_f64.powi((bits - 53).max(0))
}

const UNSUPPORTED_ESCAPE: &str = "string contains an unsupported escape";
const INVALID_ESCAPE: &str = "string contains an invalid escape";

fn scan_string(chars: &mut Chars<'_>, quote: char) -> Token {
    chars.next(); // opening quote
    let mut value = String::new();
    let mut error: Option<&'static str> = None;

    while let Some((_, ch)) = chars.next() {
        if ch == quote {
            return match error {
                Some(message) => Token::Invalid(message.into()),
                None => Token::String(value),
            };
        }

        if ch == '\n' || ch == '\r' {
            return Token::Invalid("string literal contains a line break".into());
        }

        if ch != '\\' {
            value.push(ch);
            continue;
        }

        let Some(decoded) = decode_escape(chars, true) else {
            return Token::Invalid("unterminated string literal".into());
        };
        match decoded {
            Ok(Some(decoded)) => value.push(decoded),
            Ok(None) => {}
            Err(message) => {
                error.get_or_insert(message);
            }
        }
    }

    Token::Invalid("unterminated string literal".into())
}

/// Decodes one escape sequence whose backslash was already consumed.
///
/// Returns `None` at the end of input, `Ok(None)` for a line continuation
/// that contributes no character, and `Err` for an unsupported or invalid
/// escape.
fn decode_escape(
    chars: &mut Chars<'_>,
    legacy_octal: bool,
) -> Option<Result<Option<char>, &'static str>> {
    let (_, escape) = chars.next()?;
    Some(match escape {
        'n' => Ok(Some('\n')),
        '\r' => {
            take_if(chars, '\n');
            Ok(None)
        }
        '\n' | '\u{2028}' | '\u{2029}' => Ok(None),
        'r' => Ok(Some('\r')),
        't' => Ok(Some('\t')),
        'b' => Ok(Some('\u{0008}')),
        'f' => Ok(Some('\u{000C}')),
        'v' => Ok(Some('\u{000B}')),
        '0' if !chars.peek().is_some_and(|(_, next)| next.is_ascii_digit()) => Ok(Some('\0')),
        // Sloppy-mode string literals keep legacy octal escapes (`\101`).
        '0'..='7' if legacy_octal => {
            let mut value = escape.to_digit(8).unwrap_or(0);
            let limit = if escape <= '3' { 2 } else { 1 };
            for _ in 0..limit {
                match chars.peek().and_then(|(_, next)| next.to_digit(8)) {
                    Some(digit) => {
                        value = value * 8 + digit;
                        chars.next();
                    }
                    None => break,
                }
            }
            char::from_u32(value).map(Some).ok_or(INVALID_ESCAPE)
        }
        '8' | '9' if legacy_octal => Ok(Some(escape)),
        '0'..='9' => Err(UNSUPPORTED_ESCAPE),
        'x' => read_hex_digits(chars, 2)
            .and_then(char::from_u32)
            .map(Some)
            .ok_or(INVALID_ESCAPE),
        'u' => read_unicode_escape(chars).map(Some),
        other => Ok(Some(other)),
    })
}

/// Decodes the body of a `\u` escape (the `u` already consumed), combining a
/// high surrogate with an immediately following low-surrogate `\u` escape.
fn read_unicode_escape(chars: &mut Chars<'_>) -> Result<char, &'static str> {
    let code_unit = read_unicode_code_point(chars).ok_or(INVALID_ESCAPE)?;
    if !(0xD800..=0xDBFF).contains(&code_unit) {
        // A lone low surrogate cannot be held in a Rust string.
        return Ok(char::from_u32(code_unit).unwrap_or(char::REPLACEMENT_CHARACTER));
    }

    let mut lookahead = chars.clone();
    if take_if(&mut lookahead, '\\')
        && take_if(&mut lookahead, 'u')
        && let Some(low @ 0xDC00..=0xDFFF) = read_unicode_code_point(&mut lookahead)
    {
        *chars = lookahead;
        let combined = 0x10000 + ((code_unit - 0xD800) << 10) + (low - 0xDC00);
        return char::from_u32(combined).ok_or(INVALID_ESCAPE);
    }
    // A lone high surrogate cannot be held in a Rust string either.
    Ok(char::REPLACEMENT_CHARACTER)
}

/// Reads `HHHH` or `{H...}` after `\u`, returning the code point value. A
/// braced escape is consumed through its `}` even when its value is out of
/// range, so the brace is not left behind as a separate token.
fn read_unicode_code_point(chars: &mut Chars<'_>) -> Option<u32> {
    if !take_if(chars, '{') {
        return read_hex_digits(chars, 4);
    }
    let mut value: u32 = 0;
    let mut digits = 0;
    while let Some(digit) = chars.peek().and_then(|(_, ch)| ch.to_digit(16)) {
        chars.next();
        value = value.saturating_mul(16).saturating_add(digit);
        digits += 1;
    }
    let closed = take_if(chars, '}');
    (digits > 0 && closed && value <= 0x10FFFF).then_some(value)
}

/// Reads exactly `count` hexadecimal digits, leaving a non-hex character
/// unconsumed so it is still processed as string content.
fn read_hex_digits(chars: &mut Chars<'_>, count: usize) -> Option<u32> {
    let mut value = 0;
    for _ in 0..count {
        let digit = chars.peek().and_then(|(_, ch)| ch.to_digit(16))?;
        chars.next();
        value = value * 16 + digit;
    }
    Some(value)
}

fn take_if(chars: &mut Chars<'_>, expected: char) -> bool {
    chars.next_if(|(_, ch)| *ch == expected).is_some()
}

/// Scans an identifier or keyword starting at an `ID_Start` character or `\`,
/// decoding `\u` escapes. After an error, scanning continues to the end of
/// the identifier so it becomes a single [`Token::Invalid`].
fn scan_identifier(chars: &mut Chars<'_>) -> Token {
    let mut name = String::new();
    let mut escaped = false;
    let mut error: Option<String> = None;

    while let Some((_, ch)) = chars.peek().copied() {
        let first = name.is_empty() && !escaped;
        if ch != '\\' {
            let allowed = if first {
                is_identifier_start(ch)
            } else {
                is_identifier_continue(ch)
            };
            if !allowed {
                break;
            }
            chars.next();
            name.push(ch);
            continue;
        }

        chars.next(); // '\'
        escaped = true;
        if !take_if(chars, 'u') {
            error.get_or_insert_with(|| "identifier contains an escape other than \\u".into());
            continue;
        }
        let Some(code_point) = read_unicode_code_point(chars) else {
            error.get_or_insert_with(|| "identifier contains a malformed \\u escape".into());
            continue;
        };
        let decoded = char::from_u32(code_point).filter(|&decoded| {
            if first {
                is_identifier_start(decoded)
            } else {
                is_identifier_continue(decoded)
            }
        });
        match decoded {
            Some(decoded) => name.push(decoded),
            None => {
                let position = if first { "start" } else { "continue" };
                error.get_or_insert_with(|| {
                    format!("escaped character U+{code_point:04X} cannot {position} an identifier")
                });
            }
        }
    }

    if let Some(message) = error {
        return Token::Invalid(message);
    }
    match keyword(&name) {
        Some(_) if escaped => Token::EscapedKeyword(name),
        Some(keyword) => keyword,
        None => Token::Identifier(name),
    }
}

/// Returns the keyword token spelled by `name`, if any.
fn keyword(name: &str) -> Option<Token> {
    Some(match name {
        "let" => Token::Let,
        "var" => Token::Var,
        "const" => Token::Const,
        "if" => Token::If,
        "else" => Token::Else,
        "while" => Token::While,
        "do" => Token::Do,
        "for" => Token::For,
        "function" => Token::Function,
        "return" => Token::Return,
        "throw" => Token::Throw,
        "try" => Token::Try,
        "catch" => Token::Catch,
        "finally" => Token::Finally,
        "break" => Token::Break,
        "continue" => Token::Continue,
        "switch" => Token::Switch,
        "case" => Token::Case,
        "default" => Token::Default,
        "class" => Token::Class,
        "extends" => Token::Extends,
        "new" => Token::New,
        "this" => Token::This,
        "super" => Token::Super,
        "true" => Token::True,
        "false" => Token::False,
        "null" => Token::Null,
        "undefined" => Token::Undefined,
        "typeof" => Token::Typeof,
        "void" => Token::Void,
        "delete" => Token::Delete,
        "in" => Token::In,
        "instanceof" => Token::InstanceOf,
        _ => return None,
    })
}

/// ECMAScript `IdentifierStartChar`: `ID_Start`, `$`, or `_`. Uses
/// `XID_Start`, which differs only in a few compatibility characters.
fn is_identifier_start(ch: char) -> bool {
    ch == '$' || ch == '_' || unicode_ident::is_xid_start(ch)
}

/// ECMAScript `IdentifierPartChar`: `ID_Continue`, `$`, ZWNJ, or ZWJ. Uses
/// `XID_Continue`, which differs only in a few compatibility characters.
fn is_identifier_continue(ch: char) -> bool {
    ch == '$' || ch == '\u{200C}' || ch == '\u{200D}' || unicode_ident::is_xid_continue(ch)
}

/// Scans a regular expression only when the parser expects an operand.
pub(crate) fn regexp_literal(
    source: &str,
    start: usize,
) -> Result<(String, String, usize), &'static str> {
    let chars = source[start + 1..].char_indices();
    let mut in_class = false;
    let mut escaped = false;
    for (relative, ch) in chars {
        if is_line_terminator(ch) {
            return Err("Line terminator in regular expression literal");
        }
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '[' => in_class = true,
            ']' => in_class = false,
            '/' if !in_class => {
                let end_pattern = start + 1 + relative;
                let end_slash = end_pattern + 1;
                let mut end = end_slash;
                for (offset, flag) in source[end_slash..].char_indices() {
                    if !is_identifier_continue(flag) {
                        break;
                    }
                    end = end_slash + offset + flag.len_utf8();
                }
                return Ok((
                    source[start + 1..end_pattern].into(),
                    source[end_slash..end].into(),
                    end,
                ));
            }
            _ => {}
        }
    }
    Err("Unterminated regular expression literal")
}

// Substitutions are expressions. This lexical goal handles their operand
// positions while keeping braces and comment markers inside patterns opaque.
fn template_operand_expected(tokens: &[SpannedToken]) -> bool {
    let previous = tokens.last().map(|entry| &entry.token);
    if previous == Some(&Token::RightParen) {
        return matching_open(
            tokens,
            tokens.len() - 1,
            &Token::LeftParen,
            &Token::RightParen,
        )
        .and_then(|open| open.checked_sub(1))
        .is_some_and(|index| control_parenthesis(&tokens[index].token));
    }
    if previous == Some(&Token::RightBrace) {
        let Some(open) = matching_open(
            tokens,
            tokens.len() - 1,
            &Token::LeftBrace,
            &Token::RightBrace,
        ) else {
            return false;
        };
        return match open.checked_sub(1).map(|index| &tokens[index].token) {
            Some(
                Token::Else
                | Token::Try
                | Token::Finally
                | Token::Do
                | Token::LeftBrace
                | Token::Semicolon,
            ) => true,
            Some(Token::RightParen) => {
                let Some(paren) =
                    matching_open(tokens, open - 1, &Token::LeftParen, &Token::RightParen)
                else {
                    return false;
                };
                if paren > 0 && control_parenthesis(&tokens[paren - 1].token) {
                    return true;
                }
                // A function declaration closes a statement; a function
                // expression closes an operand. Skip its optional name.
                let function =
                    if paren > 0 && matches!(tokens[paren - 1].token, Token::Identifier(_)) {
                        paren.checked_sub(2)
                    } else {
                        paren.checked_sub(1)
                    };
                function.is_some_and(|index| {
                    tokens[index].token == Token::Function
                        && index > 0
                        && matches!(tokens[index - 1].token, Token::LeftBrace | Token::Semicolon)
                })
            }
            _ => false,
        };
    }
    !matches!(
        previous,
        Some(
            Token::Identifier(_)
                | Token::Number(_)
                | Token::String(_)
                | Token::RegExp { .. }
                | Token::Template { .. }
                | Token::True
                | Token::False
                | Token::Null
                | Token::Undefined
                | Token::This
                | Token::RightBracket
                | Token::Increment
                | Token::Decrement
        )
    )
}

fn control_parenthesis(token: &Token) -> bool {
    matches!(
        token,
        Token::If | Token::While | Token::For | Token::Switch | Token::Catch
    )
}

fn matching_open(
    tokens: &[SpannedToken],
    end: usize,
    open: &Token,
    close: &Token,
) -> Option<usize> {
    let mut depth = 0;
    for index in (0..=end).rev() {
        if &tokens[index].token == close {
            depth += 1;
        }
        if &tokens[index].token == open {
            depth -= 1;
            if depth == 0 {
                return Some(index);
            }
        }
    }
    None
}
