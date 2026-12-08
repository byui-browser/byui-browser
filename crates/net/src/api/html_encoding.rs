//! Character-encoding selection for HTML documents (the HTML standard's
//! "determining the character encoding", simplified).
//!
//! Fetch's [`crate::Body::text`] decodes by the `Content-Type` charset
//! alone. Documents also honor a byte-order mark and a `<meta charset>` or
//! `<meta http-equiv="Content-Type">` declaration near the start of the
//! file, so legacy pages such as Google's windows-1252 "basic HTML" page and
//! pages that only declare their encoding in markup decode correctly.

use encoding_rs::Encoding;

/// How many leading bytes the `<meta>` prescan examines, as in the HTML
/// standard.
const PRESCAN_LIMIT: usize = 1024;

/// Decodes an HTML document's `bytes` to text.
///
/// The encoding is chosen in the HTML standard's order: a byte-order mark;
/// then the `charset` parameter of `content_type` (the response's
/// `Content-Type` value, if any); then a `<meta>` declaration in the first
/// 1024 bytes; then UTF-8. Labels are resolved with the WHATWG Encoding
/// standard, so `ISO-8859-1` and `latin1` mean windows-1252. Malformed
/// sequences become U+FFFD.
///
/// Limitations: the fallback is UTF-8 rather than a locale-dependent legacy
/// encoding, there is no content sniffing beyond the prescan, and a
/// `<meta>` that appears after the first 1024 bytes is ignored instead of
/// triggering a reparse.
pub fn decode_document(bytes: &[u8], content_type: Option<&str>) -> String {
    let encoding = document_encoding(bytes, content_type);
    let (text, used, had_errors) = encoding.decode(bytes);
    if had_errors {
        log::debug!(
            "document had malformed {} sequences; replacement characters inserted",
            used.name()
        );
    }
    text.into_owned()
}

/// Picks the encoding [`decode_document`] uses for `bytes` served with
/// `content_type`.
pub fn document_encoding(bytes: &[u8], content_type: Option<&str>) -> &'static Encoding {
    if let Some((encoding, _)) = Encoding::for_bom(bytes) {
        return encoding;
    }
    if let Some(encoding) = content_type
        .and_then(charset_parameter)
        .and_then(|label| Encoding::for_label(label.as_bytes()))
    {
        return encoding;
    }
    prescan(&bytes[..bytes.len().min(PRESCAN_LIMIT)]).unwrap_or(encoding_rs::UTF_8)
}

/// The `charset` parameter of a MIME type or `content` attribute value.
fn charset_parameter(value: &str) -> Option<String> {
    let lower = value.to_ascii_lowercase();
    let mut rest = lower.as_str();
    while let Some(index) = rest.find("charset") {
        let after = rest[index + "charset".len()..].trim_start();
        rest = after;
        let Some(after) = after.strip_prefix('=') else {
            continue;
        };
        let after = after.trim_start();
        let label = if let Some(quoted) = after.strip_prefix(['"', '\'']) {
            let quote = after.as_bytes()[0] as char;
            quoted.split(quote).next().unwrap_or_default()
        } else {
            after
                .split(|c: char| c == ';' || c.is_ascii_whitespace())
                .next()
                .unwrap_or_default()
        };
        let label = label.trim();
        return (!label.is_empty()).then(|| label.to_owned());
    }
    None
}

/// Finds an encoding declared by a `<meta>` element in `head`.
///
/// Comments are skipped. UTF-16 declarations mean UTF-8 and
/// `x-user-defined` means windows-1252, as the HTML standard requires.
fn prescan(head: &[u8]) -> Option<&'static Encoding> {
    let text: String = head.iter().map(|&byte| byte as char).collect();
    let lower = text.to_ascii_lowercase();
    let mut position = 0;
    while position < lower.len() {
        let rest = &lower[position..];
        if rest.starts_with("<!--") {
            position += rest.find("-->").map_or(rest.len(), |end| end + 3);
            continue;
        }
        if rest.starts_with("<meta")
            && rest[5..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_whitespace() || c == '/')
        {
            let end = rest.find('>').unwrap_or(rest.len());
            if let Some(encoding) = meta_encoding(&rest[5..end]) {
                return Some(encoding);
            }
            position += end.max(1);
            continue;
        }
        position += rest.chars().next().map_or(1, char::len_utf8);
    }
    None
}

/// The encoding one `<meta>` element's lowercased attribute text declares.
fn meta_encoding(attributes: &str) -> Option<&'static Encoding> {
    let attributes = parse_attributes(attributes);
    let value = |name: &str| {
        attributes
            .iter()
            .find(|(attribute, _)| attribute == name)
            .map(|(_, value)| value.as_str())
    };
    let label = if let Some(charset) = value("charset") {
        charset.trim().to_owned()
    } else if value("http-equiv").is_some_and(|v| v.trim() == "content-type") {
        charset_parameter(value("content")?)?
    } else {
        return None;
    };
    let encoding = Encoding::for_label(label.as_bytes())?;
    Some(
        if encoding == encoding_rs::UTF_16LE || encoding == encoding_rs::UTF_16BE {
            encoding_rs::UTF_8
        } else if encoding == encoding_rs::X_USER_DEFINED {
            encoding_rs::WINDOWS_1252
        } else {
            encoding
        },
    )
}

/// Splits a tag's attribute text into `(name, value)` pairs, keeping the
/// first of duplicate names.
fn parse_attributes(text: &str) -> Vec<(String, String)> {
    let mut attributes: Vec<(String, String)> = Vec::new();
    let mut chars = text.chars().peekable();
    loop {
        while chars
            .peek()
            .is_some_and(|c| c.is_ascii_whitespace() || *c == '/')
        {
            chars.next();
        }
        let mut name = String::new();
        while let Some(&c) = chars.peek() {
            if c.is_ascii_whitespace() || c == '=' || c == '/' {
                break;
            }
            name.push(c);
            chars.next();
        }
        if name.is_empty() {
            break;
        }
        while chars.peek().is_some_and(char::is_ascii_whitespace) {
            chars.next();
        }
        let mut value = String::new();
        if chars.peek() == Some(&'=') {
            chars.next();
            while chars.peek().is_some_and(char::is_ascii_whitespace) {
                chars.next();
            }
            match chars.peek().copied() {
                Some(quote @ ('"' | '\'')) => {
                    chars.next();
                    for c in chars.by_ref() {
                        if c == quote {
                            break;
                        }
                        value.push(c);
                    }
                }
                _ => {
                    while let Some(&c) = chars.peek() {
                        if c.is_ascii_whitespace() {
                            break;
                        }
                        value.push(c);
                        chars.next();
                    }
                }
            }
        }
        if !attributes.iter().any(|(existing, _)| *existing == name) {
            attributes.push((name, value));
        }
    }
    attributes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_type_charset_selects_windows_1252() {
        // "café" in windows-1252.
        let bytes = b"<p>caf\xe9</p>";
        assert_eq!(
            decode_document(bytes, Some("text/html; charset=ISO-8859-1")),
            "<p>caf\u{e9}</p>"
        );
        assert_eq!(
            document_encoding(bytes, Some("text/html;charset=\"windows-1252\"")),
            encoding_rs::WINDOWS_1252
        );
    }

    #[test]
    fn utf8_is_the_default_and_the_declared_charset() {
        let bytes = "<p>caf\u{e9}</p>".as_bytes();
        assert_eq!(decode_document(bytes, None), "<p>caf\u{e9}</p>");
        assert_eq!(
            decode_document(bytes, Some("text/html; charset=utf-8")),
            "<p>caf\u{e9}</p>"
        );
    }

    #[test]
    fn meta_charset_applies_without_a_transport_charset() {
        let bytes = b"<!doctype html><!-- <meta charset=utf-8> --><meta charset=\"latin1\"><p>\xe9";
        assert_eq!(
            document_encoding(bytes, Some("text/html")),
            encoding_rs::WINDOWS_1252
        );
        assert!(decode_document(bytes, Some("text/html")).ends_with("<p>\u{e9}"));
        let http_equiv =
            b"<META HTTP-EQUIV='Content-Type' CONTENT='text/html; charset=windows-1252'>\xe9";
        assert_eq!(
            document_encoding(http_equiv, None),
            encoding_rs::WINDOWS_1252
        );
        assert_eq!(
            document_encoding(b"<meta charset=utf-16le>", None),
            encoding_rs::UTF_8
        );
    }

    #[test]
    fn transport_charset_beats_meta_and_bom_beats_both() {
        let bytes = b"<meta charset=windows-1252>";
        assert_eq!(
            document_encoding(bytes, Some("text/html; charset=utf-8")),
            encoding_rs::UTF_8
        );
        let with_bom = b"\xef\xbb\xbf<meta charset=windows-1252>\xc3\xa9";
        assert_eq!(
            document_encoding(with_bom, Some("text/html; charset=ISO-8859-1")),
            encoding_rs::UTF_8
        );
        assert!(decode_document(with_bom, None).ends_with('\u{e9}'));
    }

    #[test]
    fn meta_after_the_prescan_window_is_ignored() {
        let mut bytes = vec![b' '; PRESCAN_LIMIT];
        bytes.extend_from_slice(b"<meta charset=windows-1252>");
        assert_eq!(document_encoding(&bytes, None), encoding_rs::UTF_8);
    }
}
