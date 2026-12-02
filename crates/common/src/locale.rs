//! The user's language preference, as sent in `Accept-Language` and exposed
//! as `navigator.language` and `navigator.languages`.

use std::sync::OnceLock;

/// The language tag used when the environment names no usable locale.
const FALLBACK_LANGUAGE: &str = "en-US";

/// Derives a BCP 47 language tag from POSIX locale environment values.
///
/// The first non-empty value of `lc_all`, `lc_messages`, then `lang` (the
/// POSIX precedence) is used. The codeset (`.UTF-8`) and modifier (`@euro`)
/// are dropped and `_` becomes `-`, so `de_DE.UTF-8` gives `de-DE`. The
/// `C` and `POSIX` locales, and values that are not language tags, give
/// `en-US`.
pub fn language_tag(lc_all: Option<&str>, lc_messages: Option<&str>, lang: Option<&str>) -> String {
    [lc_all, lc_messages, lang]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|value| !value.is_empty())
        .and_then(parse_locale)
        .unwrap_or_else(|| FALLBACK_LANGUAGE.to_owned())
}

/// Converts one POSIX locale name to a language tag, or `None` for `C`,
/// `POSIX`, and anything that is not `language[_REGION]`.
fn parse_locale(locale: &str) -> Option<String> {
    let name = locale.split(['.', '@']).next().unwrap_or_default();
    let tag = name.replace('_', "-");
    let mut parts = tag.split('-');
    let language = parts.next()?;
    let valid_language = (2..=3).contains(&language.len())
        && language.bytes().all(|byte| byte.is_ascii_alphabetic());
    let valid_rest = parts
        .clone()
        .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_alphanumeric()));
    if !valid_language || !valid_rest {
        return None;
    }
    let mut result = language.to_ascii_lowercase();
    for part in parts {
        result.push('-');
        if part.len() == 2 {
            result.push_str(&part.to_ascii_uppercase());
        } else {
            result.push_str(part);
        }
    }
    Some(result)
}

/// The value of an `Accept-Language` header preferring `language`, with its
/// base language as a fallback: `en-US` gives `en-US,en;q=0.9`, and a tag
/// without a region, such as `de`, gives `de,en;q=0.9`.
pub fn accept_language_for(language: &str) -> String {
    match language.split_once('-') {
        Some((base, _)) => format!("{language},{base};q=0.9"),
        None if language.eq_ignore_ascii_case("en") => "en,en-US;q=0.9".to_owned(),
        None => format!("{language},en;q=0.9"),
    }
}

/// The user's language tag, read once from `LC_ALL`, `LC_MESSAGES`, and
/// `LANG`. It is the value of `navigator.language`.
pub fn user_language() -> &'static str {
    static LANGUAGE: OnceLock<String> = OnceLock::new();
    LANGUAGE.get_or_init(|| {
        let var = |name| std::env::var(name).ok();
        language_tag(
            var("LC_ALL").as_deref(),
            var("LC_MESSAGES").as_deref(),
            var("LANG").as_deref(),
        )
    })
}

/// The languages of `navigator.languages`, most preferred first: the
/// [`user_language`] followed by its base language when it has a region.
pub fn user_languages() -> Vec<String> {
    let language = user_language();
    let mut languages = vec![language.to_owned()];
    if let Some((base, _)) = language.split_once('-') {
        languages.push(base.to_owned());
    }
    languages
}

/// The `Accept-Language` header value for the user's language, such as
/// `en-US,en;q=0.9`.
pub fn user_accept_language() -> String {
    accept_language_for(user_language())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posix_locales_become_language_tags() {
        assert_eq!(language_tag(None, None, Some("en_US.UTF-8")), "en-US");
        assert_eq!(language_tag(None, None, Some("de_DE@euro")), "de-DE");
        assert_eq!(language_tag(None, None, Some("fr")), "fr");
    }

    #[test]
    fn variables_follow_posix_precedence() {
        assert_eq!(
            language_tag(Some("ja_JP.UTF-8"), Some("fr_FR"), Some("de_DE")),
            "ja-JP"
        );
        assert_eq!(
            language_tag(Some(""), Some("fr_FR"), Some("de_DE")),
            "fr-FR"
        );
        assert_eq!(language_tag(None, None, Some("de_DE")), "de-DE");
    }

    #[test]
    fn c_posix_unset_and_garbage_fall_back_to_english() {
        for value in [
            None,
            Some(""),
            Some("C"),
            Some("POSIX"),
            Some("C.UTF-8"),
            Some("???"),
        ] {
            assert_eq!(language_tag(None, None, value), "en-US", "{value:?}");
        }
    }

    #[test]
    fn accept_language_prefers_the_region_then_the_base_language() {
        assert_eq!(accept_language_for("en-US"), "en-US,en;q=0.9");
        assert_eq!(accept_language_for("de-DE"), "de-DE,de;q=0.9");
        assert_eq!(accept_language_for("fr"), "fr,en;q=0.9");
        assert_eq!(accept_language_for("en"), "en,en-US;q=0.9");
    }
}
