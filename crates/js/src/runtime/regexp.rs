//! Regular expressions shared by the interpreter, VM, and string methods.
//!
//! Patterns use a bounded `fancy-regex` backend. See
//! `docs/js/regular-expressions.md` for the supported ECMAScript subset.
//! Matching uses Unicode scalar values (even without `u`), while result
//! positions use UTF-16 code units. Lone surrogates and species-based
//! subclassing are not implemented. Pattern compilation and backtracking
//! have independent limits.
//!
//! Every matching operation goes through [`regexp_exec`], which runs a
//! script-provided `exec` method when one replaces the built-in, as
//! ECMAScript's `RegExpExec` does, and the native matcher otherwise.
use std::cell::RefCell;
use std::fmt::Write as _;
use std::iter::Peekable;
use std::ops::Range;
use std::str::Chars;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use fancy_regex::{Regex, RegexBuilder};

use super::conversions::{is_truthy, to_number, to_uint32};
use super::{Function, FunctionKind, MAX_ARRAY_LENGTH, Object, host_this};
use crate::{JsError, JsErrorCategory, JsResult, Value};

/// Every supported flag, in the canonical order `.flags` reports.
const FLAGS: &str = "dgimsuvy";

/// Immutable compiled pattern; mutable `lastIndex` belongs to its JS object.
pub(crate) struct RegExpData {
    regex: Regex,
    pattern: String,
    flags: String,
}

impl RegExpData {
    fn has(&self, flag: char) -> bool {
        self.flags.contains(flag)
    }

    pub(crate) fn display(&self) -> String {
        format!("/{}/{}", escape_source(&self.pattern), self.flags)
    }

    /// Finds the first match at or after byte offset `from`. A sticky search
    /// only accepts a match that starts exactly at `from`. A successful match
    /// also updates the legacy `RegExp.$1`-style statics.
    fn find(&self, text: &str, from: usize, sticky: bool) -> JsResult<Option<Match>> {
        let captures = self.regex.captures_from_pos(text, from).map_err(|error| {
            JsError::with_context(
                JsErrorCategory::Limit,
                error.to_string(),
                "regular expression matching",
            )
        })?;
        let Some(captures) = captures else {
            return Ok(None);
        };
        let whole = captures.get(0).expect("whole match");
        if sticky && whole.start() != from {
            return Ok(None);
        }
        let ranges = captures
            .iter()
            .map(|value| value.map(|value| value.range()))
            .collect();
        let names = self
            .regex
            .capture_names()
            .enumerate()
            .filter_map(|(index, name)| name.map(|name| (name.to_owned(), index)))
            .collect();
        let matched = Match { ranges, names };
        record_legacy_match(text, &matched);
        Ok(Some(matched))
    }
}

/// A native match: byte ranges into the searched text, whole match first.
struct Match {
    ranges: Vec<Option<Range<usize>>>,
    names: Vec<(String, usize)>,
}
impl Match {
    fn range(&self) -> Range<usize> {
        self.ranges[0].clone().expect("whole match")
    }
    fn value(&self, text: &str, index: usize) -> Value {
        self.ranges
            .get(index)
            .and_then(Option::as_ref)
            .map(|range| Value::String(text[range.clone()].into()))
            .unwrap_or(Value::Undefined)
    }
    fn groups(&self, text: &str) -> Value {
        if self.names.is_empty() {
            return Value::Undefined;
        }
        let object = Object::new();
        for (name, index) in &self.names {
            object.set(name, self.value(text, *index));
        }
        Value::Object(object)
    }
    fn array(&self, text: &str, indices: bool) -> Value {
        let array = values_array(
            self.ranges
                .iter()
                .enumerate()
                .map(|(index, _)| self.value(text, index))
                .collect(),
        );
        array.set(
            "index",
            Value::Number(utf16_index(text, self.range().start) as f64),
        );
        array.set("input", Value::String(text.into()));
        array.set("groups", self.groups(text));
        if indices {
            let pairs: Vec<Value> = self
                .ranges
                .iter()
                .map(|range| match range {
                    Some(range) => Value::Array(values_array(vec![
                        Value::Number(utf16_index(text, range.start) as f64),
                        Value::Number(utf16_index(text, range.end) as f64),
                    ])),
                    None => Value::Undefined,
                })
                .collect();
            let groups = if self.names.is_empty() {
                Value::Undefined
            } else {
                let groups = Object::new();
                for (name, index) in &self.names {
                    groups.set(name, pairs[*index].clone());
                }
                Value::Object(groups)
            };
            let indices = values_array(pairs);
            indices.set("groups", groups);
            array.set("indices", Value::Array(indices));
        }
        Value::Array(array)
    }
}

/// The result of one `RegExpExec` step: either a native match, or whatever
/// object a script-defined `exec` method returned.
enum Exec {
    Native(Match),
    Script(Value),
}

impl Exec {
    /// The matched text, `result[0]` converted to a string.
    fn matched_string(&self, text: &str) -> JsResult<String> {
        match self {
            Self::Native(matched) => Ok(text[matched.range()].into()),
            Self::Script(result) => Ok(get(result, "0")?.to_string()),
        }
    }

    /// The value `exec` itself would return.
    fn into_value(self, regexp: &Object, text: &str) -> Value {
        match self {
            Self::Native(matched) => {
                matched.array(text, regexp.regexp_data().is_some_and(|data| data.has('d')))
            }
            Self::Script(result) => result,
        }
    }

    /// The parts `replace` needs, read the way ECMAScript reads them from an
    /// exec result: `0`, `index`, `length`, each capture, and `groups`.
    fn found(&self, text: &str) -> JsResult<Found> {
        match self {
            Self::Native(matched) => {
                let range = matched.range();
                Ok(Found {
                    start: range.start,
                    end: range.end,
                    matched: text[range].into(),
                    captures: (1..matched.ranges.len())
                        .map(|index| matched.value(text, index))
                        .collect(),
                    groups: matched.groups(text),
                })
            }
            Self::Script(result) => {
                let matched = get(result, "0")?.to_string();
                let length = text.encode_utf16().count();
                let position = to_integer_or_infinity(&get(result, "index")?)
                    .clamp(0.0, length as f64) as usize;
                let count = to_length(&get(result, "length")?).saturating_sub(1);
                let mut captures = Vec::new();
                for index in 1..=count.min(MAX_ARRAY_LENGTH) {
                    captures.push(match get(result, &index.to_string())? {
                        Value::Undefined => Value::Undefined,
                        value => Value::String(value.to_string()),
                    });
                }
                let end = position + matched.encode_utf16().count();
                Ok(Found {
                    start: byte_at(text, position),
                    end: byte_at(text, end),
                    matched,
                    captures,
                    groups: get(result, "groups")?,
                })
            }
        }
    }
}

/// One match prepared for substitution: byte offsets into the searched text,
/// the matched string, each capture (`undefined` or a string), and the named
/// groups object (`undefined` when there are none).
struct Found {
    start: usize,
    end: usize,
    matched: String,
    captures: Vec<Value>,
    groups: Value,
}

fn values_array(values: Vec<Value>) -> Object {
    let object = Object::new();
    object.set("length", Value::Number(values.len() as f64));
    for (index, value) in values.into_iter().enumerate() {
        object.set(index.to_string(), value);
    }
    object
}

fn compile(pattern: &str, flags: &str) -> Result<RegExpData, String> {
    let mut seen = String::new();
    for flag in flags.chars() {
        if !FLAGS.contains(flag) || seen.contains(flag) {
            return Err(format!(
                "Invalid or unsupported regular expression flag: {flag}"
            ));
        }
        seen.push(flag);
    }
    if seen.contains('u') && seen.contains('v') {
        return Err("Regular expression flags `u` and `v` cannot be combined".into());
    }
    let flags: String = FLAGS.chars().filter(|flag| seen.contains(*flag)).collect();
    let translated = translate(pattern, &flags)?;
    let regex = RegexBuilder::new(&translated)
        .case_insensitive(flags.contains('i'))
        .backtrack_limit(100_000)
        .delegate_size_limit(2 * 1024 * 1024)
        .build()
        .map_err(|error| error.to_string())?;
    Ok(RegExpData {
        regex,
        pattern: pattern.into(),
        flags,
    })
}

/// Validates literal syntax without creating script-visible mutable state.
pub(crate) fn validate(pattern: &str, flags: &str) -> Result<(), String> {
    compile(pattern, flags).map(|_| ())
}

/// Matches `input` against a standalone JavaScript pattern with full-string
/// semantics. The caller owns the HTML-specific pattern anchoring and should
/// treat an `Err` as an invalid pattern that does not participate in matching.
pub(crate) fn matches_pattern(pattern: &str, input: &str) -> Result<bool, String> {
    let anchored = format!("^(?:{pattern})$");
    let data = compile(&anchored, "v")?;
    Ok(data
        .find(input, 0, false)
        .map_err(|error| error.message)?
        .is_some())
}

/// What the translator needs to know about the whole pattern up front.
struct PatternInfo {
    /// Capturing groups still open at the current position, by number and
    /// name. A reference to one of them always matches the empty string.
    open: Vec<(usize, Option<String>)>,
    /// Number of capturing groups, so `\N` can be told apart from an octal
    /// escape.
    groups: usize,
    /// Whether any group is named, which makes `\k` a backreference.
    named: bool,
}

/// Counts capturing groups outside character classes.
fn scan_groups(pattern: &str, sets: bool) -> PatternInfo {
    let mut info = PatternInfo {
        open: Vec::new(),
        groups: 0,
        named: false,
    };
    let mut depth = 0usize;
    let mut chars = pattern.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                chars.next();
            }
            '[' if depth == 0 || sets => depth += 1,
            ']' if depth > 0 => depth -= 1,
            '(' if depth == 0 => {
                if chars.peek() != Some(&'?') {
                    info.groups += 1;
                } else {
                    let mut look = chars.clone();
                    look.next();
                    if look.next() == Some('<') && !matches!(look.peek(), Some('=' | '!')) {
                        info.groups += 1;
                        info.named = true;
                    }
                }
            }
            _ => {}
        }
    }
    info
}

/// Writes `ch` so the backend reads it as that literal character, both
/// inside and outside a character class.
fn push_literal(output: &mut String, ch: char) {
    if ch.is_alphanumeric() || ch == '_' || ch == ' ' {
        output.push(ch);
    } else {
        let _ = write!(output, "\\x{{{:x}}}", ch as u32);
    }
}

/// Writes the character with code point `code` as a literal.
///
/// Strings cannot hold lone surrogates; the lexer decodes a lone surrogate
/// escape to U+FFFD, so a lone surrogate in a pattern matches U+FFFD too.
fn push_code_point(output: &mut String, code: u32) -> Result<(), String> {
    let ch = char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER);
    push_literal(output, ch);
    Ok(())
}

/// Consumes exactly `count` hex digits, or nothing if fewer are present.
fn take_hex(chars: &mut Peekable<Chars<'_>>, count: usize) -> Option<u32> {
    let digits: String = chars.clone().take(count).collect();
    if digits.len() != count || !digits.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return None;
    }
    for _ in 0..count {
        chars.next();
    }
    u32::from_str_radix(&digits, 16).ok()
}

/// Reads the rest of a `{n}`, `{n,}`, or `{n,m}` quantifier after its `{`,
/// returning its text (including `}`) without consuming it.
fn braced_quantifier(chars: &Peekable<Chars<'_>>) -> Option<String> {
    let mut text = String::new();
    let mut look = chars.clone();
    let mut digits = 0;
    while let Some(ch) = look.next_if(char::is_ascii_digit) {
        text.push(ch);
        digits += 1;
    }
    if digits == 0 {
        return None;
    }
    if let Some(comma) = look.next_if_eq(&',') {
        text.push(comma);
        while let Some(ch) = look.next_if(char::is_ascii_digit) {
            text.push(ch);
        }
    }
    look.next_if_eq(&'}')?;
    text.push('}');
    Some(text)
}

// Map JavaScript syntax onto the backend explicitly; Rust's default \w, \d,
// \s, dot, ^, and $ have different Unicode semantics, and several escapes
// that are literals in JavaScript are operators in the backend.
fn translate(pattern: &str, flags: &str) -> Result<String, String> {
    if pattern.len() > 64 * 1024 {
        return Err("Regular expression pattern exceeds 64 KiB".into());
    }
    let unicode = flags.contains('u') || flags.contains('v');
    let sets = flags.contains('v');
    let mut info = scan_groups(pattern, sets);
    let mut output = String::new();
    let mut chars = pattern.chars().peekable();
    // Character-class nesting; only the `v` flag allows depth above one.
    let mut depth = 0usize;
    // Every open group, with its capture number and name when it captures.
    let mut groups: Vec<Option<(usize, Option<String>)>> = Vec::new();
    let mut next_group = 0;
    while let Some(ch) = chars.next() {
        let in_class = depth > 0;
        if ch == '\\' {
            let escaped = chars
                .next()
                .ok_or("Trailing backslash in regular expression")?;
            let escape = Escape {
                in_class,
                unicode,
                sets,
                info: &info,
            };
            escape.translate(escaped, &mut chars, &mut output)?;
            continue;
        }
        match ch {
            '[' if !in_class => {
                if chars.peek() == Some(&']') {
                    chars.next();
                    output.push_str("(?!)");
                } else if chars.clone().take(2).collect::<String>() == "^]" {
                    chars.next();
                    chars.next();
                    output.push_str("[\\s\\S]");
                } else {
                    depth = 1;
                    output.push(ch);
                }
            }
            // A nested class under `v`; a literal bracket otherwise.
            '[' if sets => {
                depth += 1;
                output.push('[');
                // Keep the backend from reading `[:alpha:]` as a POSIX class.
                if chars.next_if_eq(&':').is_some() {
                    push_literal(&mut output, ':');
                }
            }
            '[' => push_literal(&mut output, '['),
            ']' if in_class => {
                depth -= 1;
                output.push(']');
            }
            ']' if unicode => return Err("Lone `]` in regular expression".into()),
            ']' => push_literal(&mut output, ']'),
            // `&&` is intersection under `v`. Elsewhere `&` and `~` are plain
            // characters, though the backend treats doubled ones as set
            // operations.
            '&' if in_class => {
                if sets && chars.next_if_eq(&'&').is_some() {
                    output.push_str("&&");
                } else {
                    push_literal(&mut output, '&');
                }
            }
            '~' if in_class => {
                if sets && chars.peek() == Some(&'~') {
                    return Err("Invalid set operation `~~` in regular expression".into());
                }
                push_literal(&mut output, '~');
            }
            // `--` is difference under `v`. Elsewhere a second `-` is the end
            // of a range such as `[+--]`.
            '-' if in_class && chars.peek() == Some(&'-') => {
                chars.next();
                if sets {
                    output.push_str("--");
                } else {
                    output.push('-');
                    push_literal(&mut output, '-');
                }
            }
            '(' if !in_class => {
                let mut look = chars.clone();
                let group = if look.next_if_eq(&'?').is_none() {
                    next_group += 1;
                    Some((next_group, None))
                } else {
                    match look.next() {
                        Some(':' | '=' | '!') => None,
                        Some('<') if matches!(look.peek(), Some('=' | '!')) => None,
                        Some('<') => {
                            next_group += 1;
                            Some((next_group, Some(look.take_while(|ch| *ch != '>').collect())))
                        }
                        _ => {
                            return Err("Unsupported regular expression group extension".into());
                        }
                    }
                };
                groups.push(group);
                info.open = groups.iter().flatten().cloned().collect();
                output.push(ch);
            }
            ')' if !in_class => {
                groups.pop();
                info.open = groups.iter().flatten().cloned().collect();
                output.push(ch);
            }
            '*' | '+' | '?' if !in_class && chars.peek() == Some(&'+') => {
                return Err("Possessive quantifiers are not JavaScript syntax".into());
            }
            '{' if !in_class => {
                if let Some(quantifier) = braced_quantifier(&chars) {
                    for _ in 0..quantifier.chars().count() {
                        chars.next();
                    }
                    output.push('{');
                    output.push_str(&quantifier);
                    if chars.peek() == Some(&'+') {
                        return Err("Possessive quantifiers are not JavaScript syntax".into());
                    }
                } else if unicode {
                    return Err("Incomplete quantifier in regular expression".into());
                } else {
                    // Annex B: a `{` that starts no quantifier is a literal.
                    push_literal(&mut output, '{');
                }
            }
            '}' if !in_class => {
                if unicode {
                    return Err("Lone quantifier brackets in regular expression".into());
                }
                push_literal(&mut output, '}');
            }
            '.' if !in_class => output.push_str(if flags.contains('s') {
                "[\\s\\S]"
            } else {
                "[^\\n\\r\\u{2028}\\u{2029}]"
            }),
            '^' if !in_class => output.push_str(if flags.contains('m') {
                "(?:\\A|(?<=[\\n\\r\\u{2028}\\u{2029}]))"
            } else {
                "\\A"
            }),
            '$' if !in_class => output.push_str(if flags.contains('m') {
                "(?:\\z|(?=[\\n\\r\\u{2028}\\u{2029}]))"
            } else {
                "\\z"
            }),
            _ => output.push(ch),
        }
    }
    Ok(output)
}

/// Where a `\` escape appears, which decides what it means.
struct Escape<'a> {
    in_class: bool,
    /// The `u` or `v` flag: strict syntax, no Annex B legacy forms.
    unicode: bool,
    /// The `v` flag.
    sets: bool,
    info: &'a PatternInfo,
}

impl Escape<'_> {
    /// Translates the escape whose `\` and first character were consumed.
    fn translate(
        &self,
        escaped: char,
        chars: &mut Peekable<Chars<'_>>,
        output: &mut String,
    ) -> Result<(), String> {
        let mapped = match escaped {
            'd' => "[0-9]",
            'D' => "[^0-9]",
            'w' => "[A-Za-z0-9_]",
            'W' => "[^A-Za-z0-9_]",
            's' => {
                "[\\x09-\\x0D \\u{00a0}\\u{1680}\\u{2000}-\\u{200a}\\u{2028}\\u{2029}\\u{202f}\\u{205f}\\u{3000}\\u{feff}]"
            }
            'S' => {
                "[^\\x09-\\x0D \\u{00a0}\\u{1680}\\u{2000}-\\u{200a}\\u{2028}\\u{2029}\\u{202f}\\u{205f}\\u{3000}\\u{feff}]"
            }
            'b' if self.in_class => "\\x08",
            'B' if self.in_class => {
                if self.unicode {
                    return Err("Invalid class escape: \\B".into());
                }
                "B"
            }
            'b' => "(?:(?<=[A-Za-z0-9_])(?![A-Za-z0-9_])|(?<![A-Za-z0-9_])(?=[A-Za-z0-9_]))",
            'B' => "(?:(?<=[A-Za-z0-9_])(?=[A-Za-z0-9_])|(?<![A-Za-z0-9_])(?![A-Za-z0-9_]))",
            'f' => "\\x0c",
            'n' => "\\n",
            'r' => "\\r",
            't' => "\\t",
            'v' => "\\x0b",
            '0' if !chars.peek().is_some_and(char::is_ascii_digit) => "\\x00",
            '0'..='9' => return self.decimal(escaped, chars, output),
            'c' => {
                if let Some(letter) = chars.next_if(char::is_ascii_alphabetic) {
                    let _ = write!(output, "\\x{:02x}", (letter as u8) % 32);
                    return Ok(());
                }
                if self.unicode {
                    return Err("Invalid control escape".into());
                }
                // Annex B: `\c` without a letter is a backslash and a `c`.
                push_literal(output, '\\');
                push_literal(output, 'c');
                return Ok(());
            }
            'x' => {
                if let Some(code) = take_hex(chars, 2) {
                    return push_code_point(output, code);
                }
                if self.unicode {
                    return Err("Invalid hexadecimal escape".into());
                }
                push_literal(output, 'x');
                return Ok(());
            }
            'u' => return self.unicode_escape(chars, output),
            'p' | 'P' if self.unicode => {
                let mut name = String::new();
                if chars.next_if_eq(&'{').is_none() {
                    return Err("Invalid property name".into());
                }
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some(ch) if ch.is_ascii_alphanumeric() || ch == '_' || ch == '=' => {
                            name.push(ch)
                        }
                        _ => return Err("Invalid property name".into()),
                    }
                }
                let _ = write!(output, "\\{escaped}{{{name}}}");
                return Ok(());
            }
            'k' if self.unicode || self.info.named => {
                if self.in_class {
                    return Err("Invalid class escape: \\k".into());
                }
                let mut name = String::new();
                if chars.next_if_eq(&'<').is_none() {
                    return Err("Invalid named reference".into());
                }
                loop {
                    match chars.next() {
                        Some('>') if !name.is_empty() => break,
                        Some(ch) if ch == '$' || ch == '_' || ch.is_alphanumeric() => name.push(ch),
                        _ => return Err("Invalid named reference".into()),
                    }
                }
                // A group that has not matched (including one still open)
                // makes the reference match the empty string, as in
                // JavaScript.
                if !self
                    .info
                    .open
                    .iter()
                    .any(|(_, open)| open.as_deref() == Some(&name))
                {
                    let _ = write!(output, "(?(<{name}>)\\k<{name}>|)");
                }
                return Ok(());
            }
            'q' if self.sets && self.in_class => {
                return Err("`\\q{...}` string literals in classes are not supported".into());
            }
            '/' => "/",
            other => {
                if self.unicode && !self.identity_escape_allowed(other) {
                    return Err(format!("Invalid escape: \\{other}"));
                }
                // Annex B identity escape: the character itself.
                push_literal(output, other);
                return Ok(());
            }
        };
        output.push_str(mapped);
        Ok(())
    }

    /// Characters that `u` and `v` patterns may escape to mean themselves.
    fn identity_escape_allowed(&self, ch: char) -> bool {
        "^$\\.*+?()[]{}|/".contains(ch)
            || (self.in_class && ch == '-')
            || (self.sets && self.in_class && "&!#%,:;<=>@`~".contains(ch))
    }

    /// `\1`-style backreferences, and the legacy octal escapes they turn into
    /// when the pattern has fewer groups.
    fn decimal(
        &self,
        first: char,
        chars: &mut Peekable<Chars<'_>>,
        output: &mut String,
    ) -> Result<(), String> {
        let mut digits = String::from(first);
        while let Some(digit) = chars.next_if(char::is_ascii_digit) {
            digits.push(digit);
        }
        if !self.in_class
            && first != '0'
            && let Ok(number) = digits.parse::<usize>()
            && number <= self.info.groups
        {
            // A group that has not matched (including one still open) makes
            // the reference match the empty string, as in JavaScript; the
            // backend would fail instead.
            if !self.info.open.iter().any(|(open, _)| *open == number) {
                let _ = write!(output, "(?({number})\\{number}|)");
            }
            return Ok(());
        }
        if self.unicode {
            return Err(if self.in_class {
                "Invalid class escape".into()
            } else {
                format!("Invalid backreference: \\{digits}")
            });
        }
        // Annex B: up to three octal digits (a value of at most 0o377), then
        // any remaining digits as literal characters.
        let digits: Vec<char> = digits.chars().collect();
        let mut used = 1;
        if matches!(digits[0], '8' | '9') {
            push_literal(output, digits[0]);
        } else {
            let longest = if digits[0] <= '3' { 3 } else { 2 };
            let mut code = digits[0].to_digit(8).expect("octal digit");
            while used < digits.len() && used < longest && digits[used] <= '7' {
                code = code * 8 + digits[used].to_digit(8).expect("octal digit");
                used += 1;
            }
            push_code_point(output, code)?;
        }
        for digit in &digits[used..] {
            output.push(*digit);
        }
        Ok(())
    }

    /// `\uXXXX`, a `\uXXXX\uXXXX` surrogate pair, or `\u{...}` with `u`/`v`.
    fn unicode_escape(
        &self,
        chars: &mut Peekable<Chars<'_>>,
        output: &mut String,
    ) -> Result<(), String> {
        if self.unicode && chars.peek() == Some(&'{') {
            let digits: String = chars.clone().skip(1).take_while(|ch| *ch != '}').collect();
            let code = u32::from_str_radix(&digits, 16)
                .ok()
                .filter(|code| !digits.is_empty() && *code <= 0x10FFFF)
                .ok_or("Invalid Unicode escape")?;
            for _ in 0..digits.chars().count() + 2 {
                chars.next();
            }
            return push_code_point(output, code);
        }
        let Some(unit) = take_hex(chars, 4) else {
            if self.unicode {
                return Err("Invalid Unicode escape".into());
            }
            push_literal(output, 'u');
            return Ok(());
        };
        if (0xD800..0xDC00).contains(&unit) {
            let mut look = chars.clone();
            if look.next() == Some('\\')
                && look.next() == Some('u')
                && let Some(low) = take_hex(&mut look, 4)
                && (0xDC00..0xE000).contains(&low)
            {
                *chars = look;
                return push_code_point(output, 0x10000 + ((unit - 0xD800) << 10) + (low - 0xDC00));
            }
        }
        push_code_point(output, unit)
    }
}

fn escape_source(pattern: &str) -> String {
    if pattern.is_empty() {
        return "(?:)".into();
    }
    let mut output = String::new();
    let mut escaped = false;
    for ch in pattern.chars() {
        match ch {
            '/' if !escaped => output.push_str("\\/"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\u{2028}' => output.push_str("\\u2028"),
            '\u{2029}' => output.push_str("\\u2029"),
            _ => output.push(ch),
        }
        escaped = ch == '\\' && !escaped;
    }
    output
}

fn syntax_error(message: String) -> JsError {
    JsError::thrown(super::errors::new_error("SyntaxError", &message))
}
fn type_error_with(message: &str) -> JsError {
    JsError::thrown(super::errors::new_error("TypeError", message))
}
fn type_error() -> JsError {
    type_error_with("RegExp method requires a regular expression receiver")
}

/// Creates a fresh branded regular expression with its own writable lastIndex.
pub(crate) fn create(pattern: &str, flags: &str) -> JsResult<Object> {
    let data = Arc::new(compile(pattern, flags).map_err(syntax_error)?);
    let object = Object::with_prototype(Some(prototype()));
    object.set("lastIndex", Value::Number(0.0));
    install(&object, data);
    Ok(object)
}

/// Stores compiled pattern data and its read-only views on `object`.
fn install(object: &Object, data: Arc<RegExpData>) {
    object.set_read_only("source", Value::String(escape_source(&data.pattern)));
    object.set_read_only("flags", Value::String(data.flags.clone()));
    for (name, flag) in [
        ("global", 'g'),
        ("ignoreCase", 'i'),
        ("multiline", 'm'),
        ("dotAll", 's'),
        ("unicode", 'u'),
        ("unicodeSets", 'v'),
        ("sticky", 'y'),
        ("hasIndices", 'd'),
    ] {
        object.set_read_only(name, Value::Boolean(data.has(flag)));
    }
    object.set_regexp_data(data);
}

/// Creates the callable and constructible RegExp global, including the
/// legacy `RegExp.$1`-style statics.
pub(crate) fn constructor() -> Function {
    let function = Function::from_host_constructor(
        "RegExp",
        Arc::new(|args| construct(args, false)),
        Arc::new(|args| construct(args, true)),
    );
    function.set_own("prototype", Value::Object(prototype()));
    prototype().set_constructor(&function);
    if let FunctionKind::Host { properties, .. } = &*function.0 {
        install_legacy_statics(properties);
    }
    function
}

/// `IsRegExp`: an object whose `Symbol.match` is truthy, or, when that is
/// undefined, a branded regular expression.
fn is_regexp(object: &Object) -> JsResult<bool> {
    match object.get_property("@@match")? {
        None | Some(Value::Undefined) => Ok(object.regexp_data().is_some()),
        Some(matcher) => Ok(is_truthy(&matcher)),
    }
}

/// The pattern and flags `new RegExp(pattern, flags)` and `compile` use.
fn pattern_and_flags(pattern: &Value, flags: &Value) -> JsResult<(String, String)> {
    let defined = |value: &Value| (*value != Value::Undefined).then(|| value.to_string());
    if let Value::Object(object) = pattern {
        if let Some(data) = object.regexp_data() {
            return Ok((
                data.pattern.clone(),
                defined(flags).unwrap_or_else(|| data.flags.clone()),
            ));
        }
        if is_regexp(object)? {
            let source = object.get_property("source")?.unwrap_or(Value::Undefined);
            let flags = match defined(flags) {
                Some(flags) => Value::String(flags),
                None => object.get_property("flags")?.unwrap_or(Value::Undefined),
            };
            return Ok((
                defined(&source).unwrap_or_default(),
                defined(&flags).unwrap_or_default(),
            ));
        }
    }
    Ok((
        defined(pattern).unwrap_or_default(),
        defined(flags).unwrap_or_default(),
    ))
}

fn construct(args: &[Value], fresh: bool) -> JsResult<Value> {
    let pattern = args.first().unwrap_or(&Value::Undefined);
    let flags = args.get(1).unwrap_or(&Value::Undefined);
    if !fresh
        && *flags == Value::Undefined
        && let Value::Object(object) = pattern
        && object.regexp_data().is_some()
    {
        return Ok(Value::Object(object.clone()));
    }
    let (pattern, flags) = pattern_and_flags(pattern, flags)?;
    create(&pattern, &flags).map(Value::Object)
}

/// The built-in `exec`, kept as one function so [`regexp_exec`] can tell
/// whether a script has replaced it.
fn builtin_exec() -> Function {
    static EXEC: OnceLock<Function> = OnceLock::new();
    EXEC.get_or_init(|| {
        Function::from_host(
            "exec",
            Arc::new(|args| {
                let object = receiver()?;
                let text = argument(args.first());
                Ok(exec_match(&object, &text)?
                    .map(|matched| {
                        matched.array(&text, object.regexp_data().expect("brand").has('d'))
                    })
                    .unwrap_or(Value::Null))
            }),
        )
    })
    .clone()
}

fn prototype() -> Object {
    static PROTOTYPE: OnceLock<Object> = OnceLock::new();
    PROTOTYPE
        .get_or_init(|| {
            let object = Object::new();
            object.set("exec", Value::Function(builtin_exec()));
            object.set_method(
                "test",
                Arc::new(|args| {
                    let object = object_receiver()?;
                    Ok(Value::Boolean(
                        regexp_exec(&object, &argument(args.first()))?.is_some(),
                    ))
                }),
            );
            object.set_method(
                "toString",
                Arc::new(|_| {
                    let object = receiver()?;
                    Ok(Value::String(
                        object.regexp_data().expect("brand").display(),
                    ))
                }),
            );
            object.set_method(
                "compile",
                Arc::new(|args| {
                    let object = receiver()?;
                    let pattern = args.first().unwrap_or(&Value::Undefined);
                    let flags = args.get(1).unwrap_or(&Value::Undefined);
                    if let Value::Object(source) = pattern
                        && source.regexp_data().is_some()
                        && *flags != Value::Undefined
                    {
                        return Err(type_error_with(
                            "Cannot supply flags when compiling from another RegExp",
                        ));
                    }
                    let (pattern, flags) = pattern_and_flags(pattern, flags)?;
                    install(
                        &object,
                        Arc::new(compile(&pattern, &flags).map_err(syntax_error)?),
                    );
                    object.set_property("lastIndex", Value::Number(0.0))?;
                    Ok(Value::Object(object))
                }),
            );
            object.set_method(
                "@@match",
                Arc::new(|args| symbol_match(&object_receiver()?, &argument(args.first()))),
            );
            object.set_method(
                "@@matchAll",
                Arc::new(|args| symbol_match_all(&object_receiver()?, &argument(args.first()))),
            );
            object.set_method(
                "@@replace",
                Arc::new(|args| {
                    symbol_replace(
                        &object_receiver()?,
                        &argument(args.first()),
                        args.get(1).unwrap_or(&Value::Undefined),
                    )
                }),
            );
            object.set_method(
                "@@search",
                Arc::new(|args| symbol_search(&object_receiver()?, &argument(args.first()))),
            );
            object.set_method(
                "@@split",
                Arc::new(|args| {
                    symbol_split(&object_receiver()?, &argument(args.first()), args.get(1))
                }),
            );
            object
        })
        .clone()
}

/// `this` for methods that need a branded regular expression.
fn receiver() -> JsResult<Object> {
    match host_this() {
        Value::Object(object) if object.regexp_data().is_some() => Ok(object),
        _ => Err(type_error()),
    }
}
/// `this` for methods that accept any object with regex-like methods.
fn object_receiver() -> JsResult<Object> {
    match host_this() {
        Value::Object(object) => Ok(object),
        _ => Err(type_error()),
    }
}
fn argument(value: Option<&Value>) -> String {
    value.unwrap_or(&Value::Undefined).to_string()
}
/// Reads `value[key]`; non-objects read as `undefined`.
fn get(value: &Value, key: &str) -> JsResult<Value> {
    match value {
        Value::Object(object) | Value::Array(object) => {
            Ok(object.get_property(key)?.unwrap_or(Value::Undefined))
        }
        _ => Ok(Value::Undefined),
    }
}
fn to_integer_or_infinity(value: &Value) -> f64 {
    let number = to_number(value);
    if number.is_nan() { 0.0 } else { number.trunc() }
}
/// `ToLength`, clamped to what a `usize` can index.
fn to_length(value: &Value) -> usize {
    let number = to_integer_or_infinity(value);
    if number <= 0.0 {
        0
    } else {
        number.min(9_007_199_254_740_991.0) as usize
    }
}
fn utf16_index(text: &str, byte: usize) -> usize {
    text[..byte].encode_utf16().count()
}
fn byte_index(text: &str, units: usize) -> Option<usize> {
    let mut count = 0;
    for (byte, ch) in text.char_indices() {
        if count >= units {
            return Some(byte);
        }
        count += ch.len_utf16();
    }
    (count == units).then_some(text.len())
}
/// The byte offset of UTF-16 position `units`, clamped to the end of `text`.
fn byte_at(text: &str, units: usize) -> usize {
    byte_index(text, units).unwrap_or(text.len())
}
fn next_index(text: &str, byte: usize) -> usize {
    text[byte..]
        .chars()
        .next()
        .map(|ch| byte + ch.len_utf8())
        .unwrap_or(text.len() + 1)
}
fn set_index(object: &Object, index: usize) -> JsResult<()> {
    object.set_property("lastIndex", Value::Number(index as f64))
}
/// Moves `lastIndex` past an empty match so global loops make progress.
fn advance_last_index(object: &Object, text: &str) -> JsResult<()> {
    let index = to_length(
        &object
            .get_property("lastIndex")?
            .unwrap_or(Value::Undefined),
    );
    let next = match byte_index(text, index) {
        Some(byte) if byte < text.len() => {
            index + text[byte..].chars().next().map_or(1, char::len_utf16)
        }
        _ => index.saturating_add(1),
    };
    set_index(object, next)
}
/// The `flags` string a regex-like object reports.
fn flags_of(object: &Object) -> JsResult<String> {
    Ok(object
        .get_property("flags")?
        .unwrap_or(Value::Undefined)
        .to_string())
}
fn limit_error() -> JsError {
    JsError::with_context(
        JsErrorCategory::Limit,
        "Too many regular expression matches",
        "regular expression matching",
    )
}

/// `RegExpBuiltinExec`: native matching that reads and updates `lastIndex`
/// for global and sticky expressions.
fn exec_match(object: &Object, text: &str) -> JsResult<Option<Match>> {
    let data = object.regexp_data().ok_or_else(type_error)?;
    let stateful = data.has('g') || data.has('y');
    let from = if stateful {
        let number = to_number(
            &object
                .get_property("lastIndex")?
                .unwrap_or(Value::Undefined),
        );
        let units = if number.is_nan() || number < 0.0 {
            0
        } else {
            number as usize
        };
        let Some(byte) = byte_index(text, units) else {
            set_index(object, 0)?;
            return Ok(None);
        };
        byte
    } else {
        0
    };
    let matched = data.find(text, from, data.has('y'))?;
    if stateful {
        set_index(
            object,
            matched
                .as_ref()
                .map(|value| utf16_index(text, value.range().end))
                .unwrap_or(0),
        )?;
    }
    Ok(matched)
}

/// `RegExpExec`: calls the object's `exec` when a script has replaced the
/// built-in one, and matches natively otherwise.
fn regexp_exec(object: &Object, text: &str) -> JsResult<Option<Exec>> {
    match object.get_property("exec")? {
        Some(Value::Function(exec)) if exec != builtin_exec() => {
            match exec
                .call_with_this(Value::Object(object.clone()), &[Value::String(text.into())])?
            {
                Value::Null => Ok(None),
                result @ (Value::Object(_) | Value::Array(_)) => Ok(Some(Exec::Script(result))),
                _ => Err(type_error_with(
                    "RegExp exec method returned something other than an object or null",
                )),
            }
        }
        _ => Ok(exec_match(object, text)?.map(Exec::Native)),
    }
}

/// `RegExp.prototype[Symbol.match]`.
fn symbol_match(regexp: &Object, text: &str) -> JsResult<Value> {
    if !flags_of(regexp)?.contains('g') {
        return Ok(regexp_exec(regexp, text)?
            .map(|result| result.into_value(regexp, text))
            .unwrap_or(Value::Null));
    }
    set_index(regexp, 0)?;
    let mut matches = Vec::new();
    while let Some(result) = regexp_exec(regexp, text)? {
        let matched = result.matched_string(text)?;
        if matched.is_empty() {
            advance_last_index(regexp, text)?;
        }
        if matches.len() >= MAX_ARRAY_LENGTH {
            return Err(limit_error());
        }
        matches.push(Value::String(matched));
    }
    Ok(if matches.is_empty() {
        Value::Null
    } else {
        Value::Array(values_array(matches))
    })
}

/// `RegExp.prototype[Symbol.matchAll]`: an iterator over every match of a
/// copy of the expression, which leaves the original's `lastIndex` alone.
fn symbol_match_all(regexp: &Object, text: &str) -> JsResult<Value> {
    let flags = flags_of(regexp)?;
    let Value::Object(matcher) = construct(
        &[Value::Object(regexp.clone()), Value::String(flags.clone())],
        true,
    )?
    else {
        unreachable!("construct returns an object");
    };
    let last_index = to_length(
        &regexp
            .get_property("lastIndex")?
            .unwrap_or(Value::Undefined),
    );
    set_index(&matcher, last_index)?;
    let global = flags.contains('g');
    let text = text.to_owned();
    let done = Arc::new(AtomicBool::new(false));
    let iterator = Object::new();
    iterator.set_method(
        "next",
        Arc::new(move |_| {
            if done.load(Ordering::Relaxed) {
                return Ok(iterator_result(Value::Undefined, true));
            }
            let Some(result) = regexp_exec(&matcher, &text)? else {
                done.store(true, Ordering::Relaxed);
                return Ok(iterator_result(Value::Undefined, true));
            };
            if global {
                if result.matched_string(&text)?.is_empty() {
                    advance_last_index(&matcher, &text)?;
                }
            } else {
                done.store(true, Ordering::Relaxed);
            }
            Ok(iterator_result(result.into_value(&matcher, &text), false))
        }),
    );
    iterator.set_method("@@iterator", Arc::new(|_| Ok(host_this())));
    Ok(Value::Object(iterator))
}

fn iterator_result(value: Value, done: bool) -> Value {
    let result = Object::new();
    result.set("value", value);
    result.set("done", Value::Boolean(done));
    Value::Object(result)
}

/// `RegExp.prototype[Symbol.replace]`.
fn symbol_replace(regexp: &Object, text: &str, replacement: &Value) -> JsResult<Value> {
    let template = match replacement {
        Value::Function(_) => None,
        other => Some(other.to_string()),
    };
    let global = flags_of(regexp)?.contains('g');
    if global {
        set_index(regexp, 0)?;
    }
    let mut results = Vec::new();
    while let Some(result) = regexp_exec(regexp, text)? {
        let empty = global && result.matched_string(text)?.is_empty();
        if results.len() >= MAX_ARRAY_LENGTH {
            return Err(limit_error());
        }
        results.push(result);
        if !global {
            break;
        }
        if empty {
            advance_last_index(regexp, text)?;
        }
    }
    let mut output = String::new();
    let mut next = 0;
    for result in results {
        let found = result.found(text)?;
        let replaced = match (replacement, &template) {
            (Value::Function(function), _) => {
                let mut args = vec![Value::String(found.matched.clone())];
                args.extend(found.captures.iter().cloned());
                args.push(Value::Number(utf16_index(text, found.start) as f64));
                args.push(Value::String(text.into()));
                if found.groups != Value::Undefined {
                    args.push(found.groups.clone());
                }
                function
                    .call_with_this(Value::Undefined, &args)?
                    .to_string()
            }
            (_, Some(template)) => substitute(template, text, &found)?,
            (_, None) => unreachable!("non-function replacements have a template"),
        };
        if found.start >= next {
            output.push_str(&text[next..found.start]);
            output.push_str(&replaced);
            next = found.end.max(found.start);
        }
    }
    if next < text.len() {
        output.push_str(&text[next..]);
    }
    Ok(Value::String(output))
}

/// `RegExp.prototype[Symbol.search]`: the UTF-16 index of the first match,
/// or -1. `lastIndex` is restored afterwards.
fn symbol_search(regexp: &Object, text: &str) -> JsResult<Value> {
    let is_zero =
        |value: &Value| matches!(value, Value::Number(n) if *n == 0.0 && n.is_sign_positive());
    let previous = regexp
        .get_property("lastIndex")?
        .unwrap_or(Value::Undefined);
    if !is_zero(&previous) {
        set_index(regexp, 0)?;
    }
    let result = regexp_exec(regexp, text)?;
    let current = regexp
        .get_property("lastIndex")?
        .unwrap_or(Value::Undefined);
    if current != previous {
        regexp.set_property("lastIndex", previous)?;
    }
    Ok(match result {
        None => Value::Number(-1.0),
        Some(Exec::Native(matched)) => {
            Value::Number(utf16_index(text, matched.range().start) as f64)
        }
        Some(Exec::Script(result)) => get(&result, "index")?,
    })
}

/// `RegExp.prototype[Symbol.split]`. Splitting always uses the native
/// matcher: a replaced `exec` is not consulted, because ECMAScript runs split
/// on a fresh copy made by the species constructor, which is unsupported.
fn symbol_split(regexp: &Object, text: &str, limit: Option<&Value>) -> JsResult<Value> {
    let data = match regexp.regexp_data() {
        Some(data) => data,
        None => {
            let flags = Value::String(flags_of(regexp)?);
            let Value::Object(copy) = construct(&[Value::Object(regexp.clone()), flags], true)?
            else {
                unreachable!("construct returns an object");
            };
            copy.regexp_data().expect("brand")
        }
    };
    split(&data, text, limit)
}

/// The `Symbol` key a string method dispatches through.
fn symbol_for(method: &str) -> Option<&'static str> {
    Some(match method {
        "match" => "@@match",
        "matchAll" => "@@matchAll",
        "replace" | "replaceAll" => "@@replace",
        "search" => "@@search",
        "split" => "@@split",
        _ => return None,
    })
}

/// Runs `String.prototype.match`, `matchAll`, `replace`, `replaceAll`,
/// `search`, or `split` on `text`.
///
/// An object argument with the matching `Symbol` method handles the call,
/// as in ECMAScript; regular expressions have all of them. Otherwise
/// `match`, `matchAll`, and `search` build a regular expression from the
/// argument, and `replace`/`replaceAll` search for it as a plain string.
/// Returns `None` only for a plain-string `split`, which the string host
/// handles.
pub(super) fn string_method(name: &str, text: &str, args: &[Value]) -> JsResult<Option<Value>> {
    let Some(symbol) = symbol_for(name) else {
        return Ok(None);
    };
    let first = args.first().cloned().unwrap_or(Value::Undefined);
    let second = args.get(1).cloned().unwrap_or(Value::Undefined);
    if let Value::Object(object) = &first {
        if matches!(name, "matchAll" | "replaceAll") && is_regexp(object)? {
            let flags = object.get_property("flags")?.unwrap_or(Value::Undefined);
            if matches!(flags, Value::Undefined | Value::Null) || !flags.to_string().contains('g') {
                return Err(type_error_with(&format!(
                    "String.prototype.{name} requires a global RegExp"
                )));
            }
        }
        if let Some(Value::Function(method)) = object.get_property(symbol)? {
            let mut call_args = vec![Value::String(text.into())];
            if matches!(name, "replace" | "replaceAll" | "split") {
                call_args.push(second);
            }
            return method.call_with_this(first.clone(), &call_args).map(Some);
        }
    }
    match name {
        "match" | "matchAll" | "search" => {
            let pattern = match first {
                Value::Undefined => String::new(),
                other => other.to_string(),
            };
            let regexp = create(&pattern, if name == "matchAll" { "g" } else { "" })?;
            let method = regexp.get_property(symbol)?.unwrap_or(Value::Undefined);
            let Value::Function(method) = method else {
                return Err(type_error_with(&format!("RegExp has no {symbol} method")));
            };
            method
                .call_with_this(Value::Object(regexp), &[Value::String(text.into())])
                .map(Some)
        }
        "replace" | "replaceAll" => {
            replace_string(text, &first.to_string(), &second, name == "replaceAll").map(Some)
        }
        _ => Ok(None),
    }
}

/// `replace`/`replaceAll` with a plain-string pattern. An empty pattern
/// matches before every character and at the end (for `replaceAll`) or at
/// the start (for `replace`).
fn replace_string(text: &str, search: &str, replacement: &Value, all: bool) -> JsResult<Value> {
    let template = match replacement {
        Value::Function(_) => None,
        other => Some(other.to_string()),
    };
    let positions: Vec<usize> = match (all, search.is_empty()) {
        (false, _) => text.find(search).into_iter().collect(),
        (true, true) => text
            .char_indices()
            .map(|(byte, _)| byte)
            .chain(std::iter::once(text.len()))
            .collect(),
        (true, false) => text.match_indices(search).map(|(byte, _)| byte).collect(),
    };
    let mut output = String::new();
    let mut next = 0;
    // Running UTF-16 position, so each match costs only the text since the
    // previous one.
    let (mut counted_byte, mut counted_units) = (0, 0);
    for start in positions {
        counted_units += text[counted_byte..start].encode_utf16().count();
        counted_byte = start;
        let found = Found {
            start,
            end: start + search.len(),
            matched: search.into(),
            captures: Vec::new(),
            groups: Value::Undefined,
        };
        let replaced = match (replacement, &template) {
            (Value::Function(function), _) => function
                .call_with_this(
                    Value::Undefined,
                    &[
                        Value::String(search.into()),
                        Value::Number(counted_units as f64),
                        Value::String(text.into()),
                    ],
                )?
                .to_string(),
            (_, Some(template)) => substitute(template, text, &found)?,
            (_, None) => unreachable!("non-function replacements have a template"),
        };
        output.push_str(&text[next..start]);
        output.push_str(&replaced);
        next = found.end;
    }
    output.push_str(&text[next..]);
    Ok(Value::String(output))
}

/// `GetSubstitution`: expands `$$`, `$&`, `` $` ``, `$'`, `$1`-`$99`, and
/// `$<name>` in a replacement string.
fn substitute(replacement: &str, text: &str, found: &Found) -> JsResult<String> {
    let mut output = String::new();
    let mut chars = replacement.chars().peekable();
    let captures = found.captures.len();
    while let Some(ch) = chars.next() {
        if ch != '$' {
            output.push(ch);
            continue;
        }
        match chars.peek().copied() {
            Some('$') => {
                chars.next();
                output.push('$');
            }
            Some('&') => {
                chars.next();
                output.push_str(&found.matched);
            }
            Some('`') => {
                chars.next();
                output.push_str(&text[..found.start]);
            }
            Some('\'') => {
                chars.next();
                output.push_str(&text[found.end.min(text.len())..]);
            }
            Some(first @ '0'..='9') => {
                let mut index = first.to_digit(10).expect("digit") as usize;
                let mut lookahead = chars.clone();
                lookahead.next();
                let second = lookahead.peek().and_then(|ch| ch.to_digit(10));
                let double = second.map(|digit| index * 10 + digit as usize);
                if let Some(double) = double.filter(|index| (1..=captures).contains(index)) {
                    chars.next();
                    chars.next();
                    index = double;
                } else if (1..=captures).contains(&index) {
                    chars.next();
                } else {
                    output.push('$');
                    continue;
                }
                if let Value::String(value) = &found.captures[index - 1] {
                    output.push_str(value);
                }
            }
            Some('<') if found.groups != Value::Undefined => {
                let mut probe = chars.clone();
                probe.next();
                let mut name = String::new();
                let mut closed = false;
                for ch in probe.by_ref() {
                    if ch == '>' {
                        closed = true;
                        break;
                    }
                    name.push(ch);
                }
                if closed {
                    chars = probe;
                    match get(&found.groups, &name)? {
                        Value::Undefined => {}
                        value => output.push_str(&value.to_string()),
                    }
                } else {
                    output.push('$');
                }
            }
            _ => output.push('$'),
        }
    }
    Ok(output)
}

fn split(data: &RegExpData, text: &str, limit: Option<&Value>) -> JsResult<Value> {
    let limit = limit
        .filter(|value| **value != Value::Undefined)
        .map(to_uint32)
        .unwrap_or(u32::MAX) as usize;
    let mut values = Vec::new();
    if limit == 0 {
        return Ok(Value::Array(values_array(values)));
    }
    if text.is_empty() {
        if data.find(text, 0, false)?.is_none() {
            values.push(Value::String(String::new()));
        }
        return Ok(Value::Array(values_array(values)));
    }
    let mut cursor = 0;
    let mut from = 0;
    while from < text.len() {
        let Some(matched) = data.find(text, from, false)? else {
            break;
        };
        let range = matched.range();
        if range.end == cursor {
            from = next_index(text, from);
            continue;
        }
        if range.is_empty() && range.start == text.len() {
            break;
        }
        values.push(Value::String(text[cursor..range.start].into()));
        for index in 1..matched.ranges.len() {
            values.push(matched.value(text, index));
        }
        cursor = range.end;
        from = if range.is_empty() {
            next_index(text, range.end)
        } else {
            range.end
        };
        if values.len() >= limit {
            values.truncate(limit);
            return Ok(Value::Array(values_array(values)));
        }
    }
    values.push(Value::String(text[cursor..].into()));
    values.truncate(limit);
    Ok(Value::Array(values_array(values)))
}

/// The most recent successful match, read by the legacy `RegExp.$1`-style
/// statics. Cloning is cheap: the input text is shared.
#[derive(Clone, Default)]
pub(crate) struct LegacyMatch {
    input: Arc<str>,
    matched: Range<usize>,
    captures: Vec<Option<Range<usize>>>,
}

impl LegacyMatch {
    fn slice(&self, range: Option<&Range<usize>>) -> String {
        range
            .map(|range| self.input[range.clone()].to_owned())
            .unwrap_or_default()
    }
}

// Limitation: ECMAScript keeps these per realm; here they are per thread.
// `with_engine_stack` carries the record onto each engine thread and back, so
// callbacks the tree-walk evaluator runs on their own thread still see it.
thread_local! {
    static LAST_MATCH: RefCell<LegacyMatch> = RefCell::default();
}

/// A copy of this thread's last-match record, for carrying it to another
/// engine thread with [`legacy_restore`].
pub(crate) fn legacy_snapshot() -> LegacyMatch {
    LAST_MATCH.with(|slot| slot.borrow().clone())
}

/// Replaces this thread's last-match record.
pub(crate) fn legacy_restore(record: LegacyMatch) {
    LAST_MATCH.with(|slot| *slot.borrow_mut() = record);
}

fn record_legacy_match(text: &str, matched: &Match) {
    LAST_MATCH.with(|slot| {
        let mut last = slot.borrow_mut();
        if *last.input != *text {
            last.input = Arc::from(text);
        }
        last.matched = matched.range();
        last.captures = matched.ranges[1..].to_vec();
    });
}

/// Defines `RegExp.$1`-`$9`, `input` (`$_`), `lastMatch` (`$&`),
/// `lastParen` (`$+`), `leftContext` (`` $` ``), and `rightContext` (`$'`)
/// as read-only getters over the last successful match.
fn install_legacy_statics(properties: &Object) {
    let define = |name: String, read: fn(&LegacyMatch) -> String| {
        properties.define_accessor(
            name,
            Arc::new(move || Ok(Value::String(LAST_MATCH.with(|slot| read(&slot.borrow()))))),
            None,
        );
    };
    let captures: [fn(&LegacyMatch) -> String; 9] = [
        |last| last.slice(last.captures.first().and_then(Option::as_ref)),
        |last| last.slice(last.captures.get(1).and_then(Option::as_ref)),
        |last| last.slice(last.captures.get(2).and_then(Option::as_ref)),
        |last| last.slice(last.captures.get(3).and_then(Option::as_ref)),
        |last| last.slice(last.captures.get(4).and_then(Option::as_ref)),
        |last| last.slice(last.captures.get(5).and_then(Option::as_ref)),
        |last| last.slice(last.captures.get(6).and_then(Option::as_ref)),
        |last| last.slice(last.captures.get(7).and_then(Option::as_ref)),
        |last| last.slice(last.captures.get(8).and_then(Option::as_ref)),
    ];
    for (index, read) in captures.into_iter().enumerate() {
        define(format!("${}", index + 1), read);
    }
    let input: fn(&LegacyMatch) -> String = |last| last.input.to_string();
    let last_match: fn(&LegacyMatch) -> String = |last| last.slice(Some(&last.matched));
    let last_paren: fn(&LegacyMatch) -> String =
        |last| last.slice(last.captures.last().and_then(Option::as_ref));
    let left: fn(&LegacyMatch) -> String = |last| last.input[..last.matched.start].to_owned();
    let right: fn(&LegacyMatch) -> String = |last| last.input[last.matched.end..].to_owned();
    for (names, read) in [
        (["input", "$_"], input),
        (["lastMatch", "$&"], last_match),
        (["lastParen", "$+"], last_paren),
        (["leftContext", "$`"], left),
        (["rightContext", "$'"], right),
    ] {
        for name in names {
            define(name.into(), read);
        }
    }
}
