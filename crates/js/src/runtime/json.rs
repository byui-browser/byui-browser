//! The `JSON` namespace: `JSON.parse` (with an optional reviver) and
//! `JSON.stringify` (with a replacer function or property list, indentation,
//! `toJSON`, and cycle detection).
//!
//! Limitation: strings are UTF-8, so a `\u` escape naming a lone surrogate
//! half is replaced with U+FFFD when parsed.

use std::sync::Arc;

use super::array_methods::{array_from_values, elements};
use super::conversions::{number_to_string, to_js_string};
use super::intrinsics::{call_function, get_value_property, type_error};
use super::{Function, Object};
use crate::{JsError, JsResult, Value};

/// Builds the `JSON` namespace object.
pub(crate) fn json_namespace() -> Object {
    let json = Object::new();
    json.set_method("parse", Arc::new(parse_function));
    json.set_method("stringify", Arc::new(stringify_function));
    json.set_enumerable("parse", false);
    json.set_enumerable("stringify", false);
    json.set_read_only("@@toStringTag", Value::String("JSON".into()));
    json.set_enumerable("@@toStringTag", false);
    json
}

fn syntax_error(message: String) -> JsError {
    JsError::thrown(super::errors::new_error("SyntaxError", &message))
}

fn parse_function(args: &[Value]) -> JsResult<Value> {
    let text = to_js_string(args.first().unwrap_or(&Value::Undefined));
    let value = parse_json(&text)?;
    match args.get(1) {
        Some(Value::Function(reviver)) => {
            let holder = Object::new();
            holder.set("", value);
            revive(reviver, &Value::Object(holder), "")
        }
        _ => Ok(value),
    }
}

/// Parses JSON text into an owned JavaScript value. Invalid JSON throws
/// a JavaScript `SyntaxError`. Host callers do not supply a reviver.
pub fn parse_json(text: &str) -> JsResult<Value> {
    let mut parser = Parser {
        chars: text.chars().collect(),
        position: 0,
    };
    parser.skip_whitespace();
    let value = parser.value()?;
    parser.skip_whitespace();
    if parser.position < parser.chars.len() {
        return Err(parser.unexpected());
    }
    Ok(value)
}

fn revive(reviver: &Function, holder: &Value, key: &str) -> JsResult<Value> {
    let value = get_value_property(holder, key)?;
    if let Value::Object(object) | Value::Array(object) = &value {
        let keys: Vec<String> = match &value {
            Value::Array(_) => (0..super::array::array_len(object))
                .map(|index| index.to_string())
                .collect(),
            _ => object.enumerable_keys(),
        };
        for name in keys {
            let revived = revive(reviver, &value, &name)?;
            if revived == Value::Undefined {
                object.delete_own(&name)?;
            } else {
                object.set(name, revived);
            }
        }
    }
    call_function(
        reviver,
        holder.clone(),
        &[Value::String(key.to_owned()), value],
    )
}

struct Parser {
    chars: Vec<char>,
    position: usize,
}

impl Parser {
    fn unexpected(&self) -> JsError {
        match self.chars.get(self.position) {
            Some(character) => syntax_error(format!(
                "Unexpected token '{character}' in JSON at position {}",
                self.position
            )),
            None => syntax_error("Unexpected end of JSON input".into()),
        }
    }

    fn skip_whitespace(&mut self) {
        while matches!(
            self.chars.get(self.position),
            Some(' ' | '\t' | '\n' | '\r')
        ) {
            self.position += 1;
        }
    }

    fn expect(&mut self, character: char) -> JsResult<()> {
        if self.chars.get(self.position) == Some(&character) {
            self.position += 1;
            Ok(())
        } else {
            Err(self.unexpected())
        }
    }

    fn literal(&mut self, word: &str, value: Value) -> JsResult<Value> {
        for expected in word.chars() {
            self.expect(expected)?;
        }
        Ok(value)
    }

    fn value(&mut self) -> JsResult<Value> {
        match self.chars.get(self.position) {
            Some('{') => self.object(),
            Some('[') => self.array(),
            Some('"') => self.string().map(Value::String),
            Some('t') => self.literal("true", Value::Boolean(true)),
            Some('f') => self.literal("false", Value::Boolean(false)),
            Some('n') => self.literal("null", Value::Null),
            Some('-' | '0'..='9') => self.number(),
            _ => Err(self.unexpected()),
        }
    }

    fn object(&mut self) -> JsResult<Value> {
        self.expect('{')?;
        let object = Object::new();
        self.skip_whitespace();
        if self.chars.get(self.position) == Some(&'}') {
            self.position += 1;
            return Ok(Value::Object(object));
        }
        loop {
            self.skip_whitespace();
            if self.chars.get(self.position) != Some(&'"') {
                return Err(self.unexpected());
            }
            let key = self.string()?;
            self.skip_whitespace();
            self.expect(':')?;
            self.skip_whitespace();
            let value = self.value()?;
            object.set(key, value);
            self.skip_whitespace();
            match self.chars.get(self.position) {
                Some(',') => self.position += 1,
                Some('}') => {
                    self.position += 1;
                    return Ok(Value::Object(object));
                }
                _ => return Err(self.unexpected()),
            }
        }
    }

    fn array(&mut self) -> JsResult<Value> {
        self.expect('[')?;
        let mut values = Vec::new();
        self.skip_whitespace();
        if self.chars.get(self.position) == Some(&']') {
            self.position += 1;
            return Ok(array_from_values(values));
        }
        loop {
            self.skip_whitespace();
            values.push(self.value()?);
            if values.len() > super::MAX_ARRAY_LENGTH {
                return Err(syntax_error("JSON array is too long".into()));
            }
            self.skip_whitespace();
            match self.chars.get(self.position) {
                Some(',') => self.position += 1,
                Some(']') => {
                    self.position += 1;
                    return Ok(array_from_values(values));
                }
                _ => return Err(self.unexpected()),
            }
        }
    }

    fn hex4(&mut self) -> JsResult<u16> {
        let mut unit = 0u16;
        for _ in 0..4 {
            let digit = self
                .chars
                .get(self.position)
                .and_then(|character| character.to_digit(16))
                .ok_or_else(|| self.unexpected())?;
            unit = unit * 16 + digit as u16;
            self.position += 1;
        }
        Ok(unit)
    }

    fn string(&mut self) -> JsResult<String> {
        self.expect('"')?;
        let mut text = String::new();
        loop {
            let Some(&character) = self.chars.get(self.position) else {
                return Err(syntax_error("Unterminated string in JSON".into()));
            };
            self.position += 1;
            match character {
                '"' => return Ok(text),
                '\\' => {
                    let Some(&escape) = self.chars.get(self.position) else {
                        return Err(self.unexpected());
                    };
                    self.position += 1;
                    match escape {
                        '"' => text.push('"'),
                        '\\' => text.push('\\'),
                        '/' => text.push('/'),
                        'b' => text.push('\u{8}'),
                        'f' => text.push('\u{c}'),
                        'n' => text.push('\n'),
                        'r' => text.push('\r'),
                        't' => text.push('\t'),
                        'u' => {
                            let mut units = vec![self.hex4()?];
                            if (0xD800..0xDC00).contains(&units[0])
                                && self.chars.get(self.position) == Some(&'\\')
                                && self.chars.get(self.position + 1) == Some(&'u')
                            {
                                self.position += 2;
                                units.push(self.hex4()?);
                            }
                            text.push_str(&String::from_utf16_lossy(&units));
                        }
                        _ => {
                            self.position -= 1;
                            return Err(self.unexpected());
                        }
                    }
                }
                control if (control as u32) < 0x20 => {
                    self.position -= 1;
                    return Err(self.unexpected());
                }
                other => text.push(other),
            }
        }
    }

    fn number(&mut self) -> JsResult<Value> {
        let start = self.position;
        if self.chars.get(self.position) == Some(&'-') {
            self.position += 1;
        }
        let digits = |parser: &mut Self| {
            let begin = parser.position;
            while parser
                .chars
                .get(parser.position)
                .is_some_and(char::is_ascii_digit)
            {
                parser.position += 1;
            }
            parser.position - begin
        };
        match self.chars.get(self.position) {
            Some('0') => self.position += 1,
            Some('1'..='9') => {
                digits(self);
            }
            _ => return Err(self.unexpected()),
        }
        if self.chars.get(self.position) == Some(&'.') {
            self.position += 1;
            if digits(self) == 0 {
                return Err(self.unexpected());
            }
        }
        if matches!(self.chars.get(self.position), Some('e' | 'E')) {
            self.position += 1;
            if matches!(self.chars.get(self.position), Some('+' | '-')) {
                self.position += 1;
            }
            if digits(self) == 0 {
                return Err(self.unexpected());
            }
        }
        let text: String = self.chars[start..self.position].iter().collect();
        Ok(Value::Number(text.parse().unwrap_or(f64::NAN)))
    }
}

/// Quotes `text` as a JSON string literal.
pub(crate) fn quote(text: &str) -> String {
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('"');
    for character in text.chars() {
        match character {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            '\u{8}' => quoted.push_str("\\b"),
            '\u{c}' => quoted.push_str("\\f"),
            control if (control as u32) < 0x20 => {
                quoted.push_str(&format!("\\u{:04x}", control as u32));
            }
            other => quoted.push(other),
        }
    }
    quoted.push('"');
    quoted
}

struct Stringifier {
    replacer: Option<Function>,
    allow_list: Option<Vec<String>>,
    gap: String,
    stack: Vec<Value>,
}

fn stringify_function(args: &[Value]) -> JsResult<Value> {
    let mut stringifier = Stringifier {
        replacer: None,
        allow_list: None,
        gap: String::new(),
        stack: Vec::new(),
    };
    match args.get(1) {
        Some(Value::Function(function)) => stringifier.replacer = Some(function.clone()),
        Some(list @ Value::Array(_)) => {
            let mut names = Vec::new();
            for item in elements(list)? {
                if matches!(item, Value::String(_) | Value::Number(_)) {
                    let name = to_js_string(&item);
                    if !names.contains(&name) {
                        names.push(name);
                    }
                }
            }
            stringifier.allow_list = Some(names);
        }
        _ => {}
    }
    stringifier.gap = match args.get(2) {
        Some(Value::Number(count)) => " ".repeat(count.clamp(0.0, 10.0) as usize),
        Some(Value::String(text)) => text.chars().take(10).collect(),
        _ => String::new(),
    };
    let holder = Object::new();
    let value = args.first().cloned().unwrap_or(Value::Undefined);
    holder.set("", value.clone());
    Ok(
        match stringifier.property(&Value::Object(holder), "", value, "")? {
            Some(text) => Value::String(text),
            None => Value::Undefined,
        },
    )
}

impl Stringifier {
    /// Serializes `holder[key]` (already read as `value`), or `None` when
    /// it is omitted (`undefined`, functions, symbols).
    fn property(
        &mut self,
        holder: &Value,
        key: &str,
        mut value: Value,
        indent: &str,
    ) -> JsResult<Option<String>> {
        if matches!(value, Value::Object(_) | Value::Array(_)) {
            let to_json = get_value_property(&value, "toJSON")?;
            if let Value::Function(to_json) = to_json {
                value = call_function(&to_json, value, &[Value::String(key.to_owned())])?;
            }
        }
        if let Some(replacer) = &self.replacer {
            value = call_function(
                replacer,
                holder.clone(),
                &[Value::String(key.to_owned()), value],
            )?;
        }
        if let Value::Object(object) = &value {
            if let Some(Value::Boolean(boolean)) = object.get_own("[[BooleanData]]") {
                value = Value::Boolean(boolean);
            } else if object.get_own(super::builtins::SYMBOL_KEY).is_some() {
                return Ok(None);
            }
        }
        Ok(match value {
            Value::Null => Some("null".into()),
            Value::Boolean(boolean) => Some(boolean.to_string()),
            Value::String(text) => Some(quote(&text)),
            Value::Number(number) if number.is_finite() => Some(number_to_string(number)),
            Value::Number(_) => Some("null".into()),
            Value::Undefined | Value::Function(_) => None,
            object @ (Value::Object(_) | Value::Array(_)) => {
                if self.stack.contains(&object) {
                    return Err(type_error("Converting circular structure to JSON"));
                }
                if self.stack.len() > 512 {
                    return Err(type_error("JSON.stringify nesting is too deep"));
                }
                self.stack.push(object.clone());
                let inner = format!("{indent}{}", self.gap);
                let text = if matches!(object, Value::Array(_)) {
                    self.array(&object, &inner, indent)?
                } else {
                    self.object(&object, &inner, indent)?
                };
                self.stack.pop();
                Some(text)
            }
        })
    }

    fn wrap(
        &self,
        open: char,
        close: char,
        parts: Vec<String>,
        inner: &str,
        indent: &str,
    ) -> String {
        if parts.is_empty() {
            return format!("{open}{close}");
        }
        if self.gap.is_empty() {
            format!("{open}{}{close}", parts.join(","))
        } else {
            let separator = format!(",\n{inner}");
            format!("{open}\n{inner}{}\n{indent}{close}", parts.join(&separator))
        }
    }

    fn array(&mut self, array: &Value, inner: &str, indent: &str) -> JsResult<String> {
        let mut parts = Vec::new();
        for (index, item) in elements(array)?.into_iter().enumerate() {
            let text = self.property(array, &index.to_string(), item, inner)?;
            parts.push(text.unwrap_or_else(|| "null".into()));
        }
        Ok(self.wrap('[', ']', parts, inner, indent))
    }

    fn object(&mut self, object: &Value, inner: &str, indent: &str) -> JsResult<String> {
        let keys = match (&self.allow_list, object) {
            (Some(list), _) => list.clone(),
            (None, Value::Object(table)) => table
                .enumerable_keys()
                .into_iter()
                .filter(|key| !key.starts_with("@@") && !key.starts_with("[["))
                .collect(),
            _ => Vec::new(),
        };
        let mut parts = Vec::new();
        let colon = if self.gap.is_empty() { ":" } else { ": " };
        for key in keys {
            let value = get_value_property(object, &key)?;
            if let Some(text) = self.property(object, &key, value, inner)? {
                parts.push(format!("{}{colon}{text}", quote(&key)));
            }
        }
        Ok(self.wrap('{', '}', parts, inner, indent))
    }
}
