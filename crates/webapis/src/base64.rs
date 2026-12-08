//! The HTML `btoa()` and `atob()` forgiving-base64 helpers.
//!
//! Strings are treated as sequences of code points; `btoa` rejects any code
//! point above U+00FF with an `InvalidCharacterError`, and `atob` returns one
//! character per decoded byte (Latin-1), as the HTML Standard specifies.

use std::sync::Arc;

use js::{JsError, JsResult, Object, Value};

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn invalid_character(message: &str) -> JsError {
    let error = Object::new();
    error.set("name", Value::String("InvalidCharacterError".into()));
    error.set("message", Value::String(message.into()));
    error.set("code", Value::Number(5.0));
    JsError::thrown(Value::Object(error))
}

fn argument_string(arguments: &[Value]) -> String {
    match arguments.first() {
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
        None => "undefined".into(),
    }
}

/// Encodes `input` (Latin-1 code points) as base64.
pub fn btoa(input: &str) -> JsResult<String> {
    let mut bytes = Vec::with_capacity(input.len());
    for character in input.chars() {
        let code = u32::from(character);
        if code > 0xFF {
            return Err(invalid_character(
                "Failed to execute 'btoa': The string to be encoded contains characters outside of the Latin1 range.",
            ));
        }
        bytes.push(code as u8);
    }
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let triple = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for index in 0..4 {
            if index <= chunk.len() {
                output.push(ALPHABET[(triple >> (18 - 6 * index) & 63) as usize] as char);
            } else {
                output.push('=');
            }
        }
    }
    Ok(output)
}

/// Decodes forgiving-base64 `input` into a string of Latin-1 characters.
pub fn atob(input: &str) -> JsResult<String> {
    let mut data: Vec<u8> = input
        .bytes()
        .filter(|byte| !matches!(byte, b' ' | b'\t' | b'\n' | b'\x0c' | b'\r'))
        .collect();
    if data.len().is_multiple_of(4) && data.ends_with(b"==") {
        data.truncate(data.len() - 2);
    } else if data.len().is_multiple_of(4) && data.ends_with(b"=") {
        data.truncate(data.len() - 1);
    }
    let invalid = || {
        invalid_character(
            "Failed to execute 'atob': The string to be decoded is not correctly encoded.",
        )
    };
    if data.len() % 4 == 1 {
        return Err(invalid());
    }
    let mut output = String::with_capacity(data.len() * 3 / 4);
    let mut buffer = 0u32;
    let mut bits = 0;
    for byte in data {
        let value = ALPHABET
            .iter()
            .position(|candidate| *candidate == byte)
            .ok_or_else(invalid)? as u32;
        buffer = buffer << 6 | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push(char::from((buffer >> bits & 0xFF) as u8));
        }
    }
    Ok(output)
}

/// Installs `btoa` and `atob` as methods of `window`.
pub(crate) fn install(window: &Object) {
    window.set_method(
        "btoa",
        Arc::new(|arguments| Ok(Value::String(btoa(&argument_string(arguments))?))),
    );
    window.set_method(
        "atob",
        Arc::new(|arguments| Ok(Value::String(atob(&argument_string(arguments))?))),
    );
}

#[cfg(test)]
mod tests {
    use super::{atob, btoa};

    #[test]
    fn round_trips_latin1_and_rejects_bad_input() {
        assert_eq!(btoa("Hello").unwrap(), "SGVsbG8=");
        assert_eq!(btoa("").unwrap(), "");
        assert_eq!(btoa("\u{ff}a").unwrap(), "/2E=");
        assert_eq!(atob("SGVsbG8=").unwrap(), "Hello");
        assert_eq!(atob(" SGVs bG8 ").unwrap(), "Hello");
        assert_eq!(atob(&btoa("\u{ff}a").unwrap()).unwrap(), "\u{ff}a");
        assert!(btoa("\u{100}").is_err());
        assert!(atob("S").is_err());
        assert!(atob("SG!s").is_err());
    }
}
