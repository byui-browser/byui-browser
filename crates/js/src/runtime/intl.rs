//! The `Intl` namespace: `NumberFormat`, `DateTimeFormat`, `PluralRules`,
//! `Collator`, `RelativeTimeFormat`, `ListFormat`, `Locale`, and
//! `getCanonicalLocales`.
//!
//! The engine has no ICU dependency, so all locale data is hand-written for
//! English (`en-US`).
//!
//! Limitations (intentional, documented here once for the whole module):
//!
//! - Any requested locale whose language is not `en` falls back to `en-US`.
//!   Locales with language `en` (for example `en-GB`) are accepted and echoed
//!   by `resolvedOptions().locale`, but they format with `en-US` data.
//!   `supportedLocalesOf` reports only `en` locales as supported.
//! - The local time zone is always UTC (see `date.rs`). `timeZone` accepts any
//!   well-formed name and reports it back, but dates are always formatted as
//!   UTC.
//! - `hour12: false` selects the `h23` cycle. A plain space (not U+202F)
//!   precedes `AM`/`PM`, matching what browsers ship.
//! - `Collator` approximates the Unicode collation order: punctuation sorts
//!   before digits, digits before letters, letters compare case-insensitively
//!   after stripping common Latin accents, and ties break on accent and then
//!   case (lowercase first). Scripts other than Latin compare by code point.
//! - `NumberFormat` supports decimal, percent, currency, and a small table of
//!   units; `notation: "compact"` covers K/M/B/T. Rounding is half away from
//!   zero on the shortest decimal representation of the number. `BigInt`
//!   arguments and `formatRange` are not supported.
//! - `ListFormat.format` accepts arrays (not arbitrary iterables).
//! - `DateTimeFormat` has no era, `dayPeriod`, `formatRange`, or non-Gregorian
//!   calendars.

use std::any::Any;
use std::cmp::Ordering;
use std::sync::{Arc, OnceLock};

use super::array_methods::{array_from_values, elements};
use super::conversions::{is_truthy, to_js_string, to_number};
use super::date::{Fields, SLOT, fields, now};
use super::intrinsics::{get_value_property, range_error, type_error};
use super::{Function, Object, host_this};
use crate::{HostFunction, JsResult, Value};

/// One formatted piece: a `formatToParts` type and its text.
type Part = (&'static str, String);

// ---------------------------------------------------------------------------
// Option and locale helpers
// ---------------------------------------------------------------------------

/// A read-only view of an `options` argument.
struct Opts(Value);

impl Opts {
    fn new(value: Option<&Value>) -> JsResult<Opts> {
        match value {
            None | Some(Value::Undefined) => Ok(Opts(Value::Undefined)),
            Some(Value::Null) => Err(type_error("Cannot convert null to object")),
            Some(v @ (Value::Object(_) | Value::Array(_) | Value::Function(_))) => {
                Ok(Opts(v.clone()))
            }
            Some(_) => Ok(Opts(Value::Undefined)),
        }
    }

    fn raw(&self, key: &str) -> JsResult<Value> {
        if matches!(self.0, Value::Undefined) {
            return Ok(Value::Undefined);
        }
        get_value_property(&self.0, key)
    }

    /// A string option restricted to `allowed` (any string when empty).
    fn string(&self, key: &str, allowed: &[&str]) -> JsResult<Option<String>> {
        match self.raw(key)? {
            Value::Undefined => Ok(None),
            value => {
                let text = to_js_string(&value);
                if allowed.is_empty() || allowed.contains(&text.as_str()) {
                    Ok(Some(text))
                } else {
                    Err(range_error(&format!(
                        "Value {text} out of range for Intl options property {key}"
                    )))
                }
            }
        }
    }

    fn boolean(&self, key: &str) -> JsResult<Option<bool>> {
        match self.raw(key)? {
            Value::Undefined => Ok(None),
            value => Ok(Some(is_truthy(&value))),
        }
    }

    fn number(&self, key: &str, min: f64, max: f64) -> JsResult<Option<usize>> {
        match self.raw(key)? {
            Value::Undefined => Ok(None),
            value => {
                let number = to_number(&value);
                if number.is_nan() || number < min || number > max {
                    return Err(range_error(&format!("{key} value is out of range.")));
                }
                Ok(Some(number.floor() as usize))
            }
        }
    }
}

/// Canonicalizes one BCP 47 tag (case normalization and validation only).
fn canonicalize_tag(tag: &str) -> JsResult<String> {
    let invalid = || range_error(&format!("Incorrect locale information provided: {tag}"));
    let mut out: Vec<String> = Vec::new();
    let mut singleton = false;
    for (index, subtag) in tag.split('-').enumerate() {
        if subtag.is_empty()
            || subtag.len() > 8
            || !subtag.chars().all(|c| c.is_ascii_alphanumeric())
        {
            return Err(invalid());
        }
        if index == 0 {
            let alpha = subtag.chars().all(|c| c.is_ascii_alphabetic());
            if !alpha || !matches!(subtag.len(), 2 | 3 | 5..=8) {
                return Err(invalid());
            }
            out.push(subtag.to_ascii_lowercase());
        } else if singleton {
            out.push(subtag.to_ascii_lowercase());
        } else if subtag.len() == 1 {
            singleton = true;
            out.push(subtag.to_ascii_lowercase());
        } else if subtag.len() == 4 && subtag.chars().all(|c| c.is_ascii_alphabetic()) {
            let lower = subtag.to_ascii_lowercase();
            out.push(format!(
                "{}{}",
                lower[..1].to_ascii_uppercase(),
                &lower[1..]
            ));
        } else if (subtag.len() == 2 && subtag.chars().all(|c| c.is_ascii_alphabetic()))
            || (subtag.len() == 3 && subtag.chars().all(|c| c.is_ascii_digit()))
        {
            out.push(subtag.to_ascii_uppercase());
        } else {
            out.push(subtag.to_ascii_lowercase());
        }
    }
    Ok(out.join("-"))
}

/// The canonical tags named by a `locales` argument.
fn locale_list(locales: Option<&Value>) -> JsResult<Vec<String>> {
    let one = |value: &Value| -> JsResult<String> {
        match value {
            Value::String(text) => canonicalize_tag(text),
            Value::Object(object) => match object.internal::<LocaleState>() {
                Some(state) => Ok(state.tag.clone()),
                None => Err(type_error("Incorrect locale information provided")),
            },
            _ => Err(type_error("Incorrect locale information provided")),
        }
    };
    let mut result: Vec<String> = Vec::new();
    match locales {
        None | Some(Value::Undefined) => {}
        Some(Value::Null) => return Err(type_error("Cannot convert null to object")),
        Some(value @ Value::String(_)) => result.push(one(value)?),
        Some(Value::Object(object)) if object.internal::<LocaleState>().is_some() => {
            result.push(one(&Value::Object(object.clone()))?)
        }
        Some(value @ (Value::Object(_) | Value::Array(_))) => {
            for item in elements(value)? {
                let tag = one(&item)?;
                if !result.contains(&tag) {
                    result.push(tag);
                }
            }
        }
        Some(_) => {}
    }
    Ok(result)
}

fn is_english(tag: &str) -> bool {
    tag == "en" || tag.starts_with("en-")
}

/// The locale a constructor resolves: the first English request (without its
/// Unicode extension), otherwise `en-US`.
fn resolve_locale(locales: Option<&Value>) -> JsResult<String> {
    for tag in locale_list(locales)? {
        if is_english(&tag) {
            let base = tag.split("-u-").next().unwrap_or(&tag);
            return Ok(base.to_owned());
        }
    }
    Ok("en-US".into())
}

fn strings_value(items: Vec<String>) -> Value {
    array_from_values(items.into_iter().map(Value::String).collect())
}

fn parts_value(parts: Vec<Part>) -> Value {
    array_from_values(
        parts
            .into_iter()
            .map(|(kind, text)| {
                let object = Object::new();
                object.set("type", Value::String(kind.into()));
                object.set("value", Value::String(text));
                Value::Object(object)
            })
            .collect(),
    )
}

fn join_parts(parts: &[Part]) -> String {
    parts.iter().map(|(_, text)| text.as_str()).collect()
}

fn arg(args: &[Value], index: usize) -> Value {
    args.get(index).cloned().unwrap_or(Value::Undefined)
}

// ---------------------------------------------------------------------------
// Class plumbing
// ---------------------------------------------------------------------------

fn this_state<S: Any + Send + Sync>(class: &str) -> JsResult<Arc<S>> {
    match host_this() {
        Value::Object(object) => object.internal::<S>(),
        _ => None,
    }
    .ok_or_else(|| {
        type_error(&format!(
            "Method Intl.{class} called on incompatible receiver"
        ))
    })
}

fn method(prototype: &Object, name: &str, body: HostFunction) {
    prototype.set_method(name, body);
    prototype.set_enumerable(name, false);
}

fn getter<S: Any + Send + Sync>(
    prototype: &Object,
    class: &'static str,
    name: &str,
    read: fn(&S) -> Value,
) {
    let function =
        Function::from_host(name, Arc::new(move |_| Ok(read(&*this_state::<S>(class)?))));
    prototype.define_receiver_accessor(name, Some(function), None);
}

/// A getter returning a function bound to the instance (`format`, `compare`),
/// created once per instance.
fn bound_getter<S: Any + Send + Sync>(
    prototype: &Object,
    class: &'static str,
    name: &str,
    cell: fn(&S) -> &OnceLock<Function>,
    call: fn(&S, &[Value]) -> JsResult<Value>,
) {
    let function = Function::from_host(
        name,
        Arc::new(move |_| {
            let state = this_state::<S>(class)?;
            let bound = cell(&state).get_or_init(|| {
                let inner = state.clone();
                Function::from_host("", Arc::new(move |args| call(&inner, args)))
            });
            Ok(Value::Function(bound.clone()))
        }),
    );
    prototype.define_receiver_accessor(name, Some(function), None);
}

/// Builds an `Intl` constructor whose instances carry a native `S`.
fn class<S: Any + Send + Sync>(
    name: &'static str,
    make: fn(&[Value]) -> JsResult<S>,
    setup: impl FnOnce(&Object),
) -> Function {
    let prototype = Object::new();
    setup(&prototype);
    prototype.set_read_only("@@toStringTag", Value::String(format!("Intl.{name}")));
    prototype.set_enumerable("@@toStringTag", false);
    let proto = prototype.clone();
    let build: HostFunction = Arc::new(move |args| {
        let state = make(args)?;
        let object = Object::with_prototype(Some(proto.clone()));
        object.set_internal(Arc::new(state));
        Ok(Value::Object(object))
    });
    let constructor = Function::from_host_constructor(name, build.clone(), build);
    constructor.set_own("length", Value::Number(0.0));
    constructor.set_own("prototype", Value::Object(prototype.clone()));
    prototype.set("constructor", Value::Function(constructor.clone()));
    prototype.set_enumerable("constructor", false);
    let supported = Function::from_host(
        "supportedLocalesOf",
        Arc::new(|args| {
            let tags = locale_list(args.first())?
                .into_iter()
                .filter(|tag| is_english(tag))
                .collect();
            Ok(strings_value(tags))
        }),
    );
    supported.set_own("length", Value::Number(1.0));
    constructor.set_own("supportedLocalesOf", Value::Function(supported));
    constructor
}

/// The shared `Intl` namespace object.
pub(crate) fn intl_namespace() -> Object {
    static NAMESPACE: OnceLock<Object> = OnceLock::new();
    NAMESPACE.get_or_init(build_namespace).clone()
}

fn build_namespace() -> Object {
    let intl = Object::new();
    let add = |name: &str, function: Function| {
        intl.set(name, Value::Function(function));
        intl.set_enumerable(name, false);
    };
    add("NumberFormat", number_format_class());
    add("DateTimeFormat", date_time_format_class());
    add("PluralRules", plural_rules_class());
    add("Collator", collator_class());
    add("RelativeTimeFormat", relative_time_format_class());
    add("ListFormat", list_format_class());
    add("Locale", locale_class());
    intl.set_method(
        "getCanonicalLocales",
        Arc::new(|args| Ok(strings_value(locale_list(args.first())?))),
    );
    intl.set_enumerable("getCanonicalLocales", false);
    intl.set_read_only("@@toStringTag", Value::String("Intl".into()));
    intl.set_enumerable("@@toStringTag", false);
    intl
}

// ---------------------------------------------------------------------------
// Decimal digit arithmetic
// ---------------------------------------------------------------------------

/// The shortest decimal digits of finite `x >= 0` times `10^shift`, as all
/// digits plus the number of integer digits (no leading zeros).
fn digits_of(x: f64, shift: i32) -> (Vec<u8>, usize) {
    let text = format!("{x:e}");
    let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0) + shift;
    let digits: Vec<u8> = mantissa
        .bytes()
        .filter(u8::is_ascii_digit)
        .map(|b| b - b'0')
        .collect();
    if digits.iter().all(|d| *d == 0) {
        return (Vec::new(), 0);
    }
    let point = exponent + 1;
    if point <= 0 {
        let mut all = vec![0; (-point) as usize];
        all.extend(digits);
        (all, 0)
    } else {
        let point = point as usize;
        let mut all = digits;
        while all.len() < point {
            all.push(0);
        }
        (all, point)
    }
}

/// Rounds half away from zero so that only the first `keep` digits remain.
fn round_at(all: &mut Vec<u8>, int_len: &mut usize, keep: usize) {
    if keep >= all.len() {
        return;
    }
    let up = all[keep] >= 5;
    all.truncate(keep);
    while all.len() < *int_len {
        all.push(0);
    }
    if up {
        let mut index = all.len();
        loop {
            if index == 0 {
                all.insert(0, 1);
                *int_len += 1;
                break;
            }
            index -= 1;
            if all[index] == 9 {
                all[index] = 0;
            } else {
                all[index] += 1;
                break;
            }
        }
    }
}

/// Digit-count settings for one rendering.
#[derive(Clone, Copy)]
struct Mode {
    min_int: usize,
    min_fd: usize,
    max_fd: usize,
    /// Significant-digit bounds; when present they replace the fraction
    /// digit bounds.
    sig: Option<(usize, usize)>,
}

/// Rounds and pads `x >= 0`, returning the integer and fraction digits.
fn render(x: f64, shift: i32, mode: Mode) -> (Vec<u8>, Vec<u8>) {
    let (mut all, mut int_len) = digits_of(x, shift);
    let first = all.iter().position(|d| *d != 0);
    match (mode.sig, first) {
        (Some((_, max_sd)), Some(first)) => round_at(&mut all, &mut int_len, first + max_sd),
        (None, _) => {
            let keep = int_len + mode.max_fd;
            round_at(&mut all, &mut int_len, keep)
        }
        _ => {}
    }
    let first = all.iter().position(|d| *d != 0);
    let mut int: Vec<u8> = all[..int_len.min(all.len())].to_vec();
    let mut frac: Vec<u8> = all[int_len.min(all.len())..].to_vec();
    let (min_frac, _) = match (mode.sig, first) {
        (Some((min_sd, _)), Some(first)) => {
            // Fraction digits needed so at least `min_sd` significant digits show.
            let needed = (first + min_sd).saturating_sub(int_len);
            (needed, 0)
        }
        (Some((min_sd, _)), None) => (min_sd.saturating_sub(1), 0),
        (None, _) => (mode.min_fd, mode.min_fd),
    };
    while frac.len() > min_frac && frac.last() == Some(&0) {
        frac.pop();
    }
    while frac.len() < min_frac {
        frac.push(0);
    }
    while int.len() < mode.min_int.max(1) {
        int.insert(0, 0);
    }
    (int, frac)
}

fn digit_string(digits: &[u8]) -> String {
    digits.iter().map(|d| char::from(b'0' + d)).collect()
}

fn grouped_parts(int: &[u8], grouping: bool, parts: &mut Vec<Part>) {
    let text = digit_string(int);
    if !grouping || text.len() <= 3 {
        parts.push(("integer", text));
        return;
    }
    let first = text.len() % 3;
    let mut start = 0;
    let mut end = if first == 0 { 3 } else { first };
    loop {
        if start > 0 {
            parts.push(("group", ",".into()));
        }
        parts.push(("integer", text[start..end].to_owned()));
        start = end;
        if start >= text.len() {
            break;
        }
        end += 3;
    }
}

// ---------------------------------------------------------------------------
// Intl.NumberFormat
// ---------------------------------------------------------------------------

struct NumberFormatState {
    locale: String,
    style: String,
    currency: Option<String>,
    currency_display: String,
    unit: Option<String>,
    unit_display: String,
    mode: Mode,
    /// Whether the caller set any digit option (disables compact defaults).
    explicit_digits: bool,
    grouping: bool,
    compact: bool,
    compact_long: bool,
    sign_display: String,
    bound: OnceLock<Function>,
}

const UNITS: &[(&str, &str, &str, bool)] = &[
    ("kilometer", "km", "kilometer", true),
    ("meter", "m", "meter", true),
    ("centimeter", "cm", "centimeter", true),
    ("millimeter", "mm", "millimeter", true),
    ("mile", "mi", "mile", true),
    ("foot", "ft", "foot", true),
    ("inch", "in", "inch", true),
    ("kilogram", "kg", "kilogram", true),
    ("gram", "g", "gram", true),
    ("pound", "lb", "pound", true),
    ("liter", "L", "liter", true),
    ("second", "sec", "second", true),
    ("minute", "min", "minute", true),
    ("hour", "hr", "hour", true),
    ("day", "day", "day", true),
    ("week", "wk", "week", true),
    ("month", "mth", "month", true),
    ("year", "yr", "year", true),
    ("millisecond", "ms", "millisecond", true),
    ("byte", "byte", "byte", true),
    ("kilobyte", "kB", "kilobyte", true),
    ("megabyte", "MB", "megabyte", true),
    ("gigabyte", "GB", "gigabyte", true),
    ("terabyte", "TB", "terabyte", true),
    ("percent", "%", "percent", false),
    ("celsius", "°C", "degree Celsius", false),
    ("fahrenheit", "°F", "degree Fahrenheit", false),
    ("kilometer-per-hour", "km/h", "kilometer per hour", true),
    ("mile-per-hour", "mph", "mile per hour", true),
];

fn currency_symbol(code: &str) -> Option<&'static str> {
    Some(match code {
        "USD" => "$",
        "EUR" => "€",
        "GBP" => "£",
        "JPY" => "¥",
        "INR" => "₹",
        "KRW" => "₩",
        "CAD" => "CA$",
        "AUD" => "A$",
        "CNY" => "CN¥",
        "MXN" => "MX$",
        "BRL" => "R$",
        "ILS" => "₪",
        "VND" => "₫",
        _ => return None,
    })
}

fn currency_name(code: &str) -> Option<&'static str> {
    Some(match code {
        "USD" => "US dollars",
        "EUR" => "euros",
        "GBP" => "British pounds",
        "JPY" => "Japanese yen",
        "CAD" => "Canadian dollars",
        "AUD" => "Australian dollars",
        _ => return None,
    })
}

fn currency_digits(code: &str) -> usize {
    match code {
        "JPY" | "KRW" | "VND" | "CLP" | "ISK" | "UGX" => 0,
        "BHD" | "KWD" | "OMR" | "JOD" | "TND" => 3,
        _ => 2,
    }
}

impl NumberFormatState {
    fn new(locales: Option<&Value>, options: Option<&Value>) -> JsResult<Self> {
        let locale = resolve_locale(locales)?;
        let o = Opts::new(options)?;
        let style = o
            .string("style", &["decimal", "percent", "currency", "unit"])?
            .unwrap_or_else(|| "decimal".into());
        let mut currency = o.string("currency", &[])?;
        if let Some(code) = &currency {
            if code.len() != 3 || !code.chars().all(|c| c.is_ascii_alphabetic()) {
                return Err(range_error(&format!("Invalid currency code : {code}")));
            }
            currency = Some(code.to_ascii_uppercase());
        }
        let currency_display = o
            .string(
                "currencyDisplay",
                &["code", "symbol", "narrowSymbol", "name"],
            )?
            .unwrap_or_else(|| "symbol".into());
        let unit = o.string("unit", &[])?;
        let unit_display = o
            .string("unitDisplay", &["short", "narrow", "long"])?
            .unwrap_or_else(|| "short".into());
        if style == "currency" && currency.is_none() {
            return Err(type_error("Currency code is required with currency style."));
        }
        if style == "unit" {
            match &unit {
                None => return Err(type_error("Unit is required with unit style.")),
                Some(name) if !UNITS.iter().any(|(id, ..)| id == name) => {
                    return Err(range_error(&format!(
                        "Invalid unit argument for Intl.NumberFormat(): {name}"
                    )));
                }
                _ => {}
            }
        }
        let notation = o
            .string(
                "notation",
                &["standard", "scientific", "engineering", "compact"],
            )?
            .unwrap_or_else(|| "standard".into());
        let compact_display = o
            .string("compactDisplay", &["short", "long"])?
            .unwrap_or_else(|| "short".into());
        let sign_display = o
            .string(
                "signDisplay",
                &["auto", "never", "always", "exceptZero", "negative"],
            )?
            .unwrap_or_else(|| "auto".into());
        let min_int = o.number("minimumIntegerDigits", 1.0, 21.0)?.unwrap_or(1);
        let min_fd_opt = o.number("minimumFractionDigits", 0.0, 100.0)?;
        let max_fd_opt = o.number("maximumFractionDigits", 0.0, 100.0)?;
        let min_sd_opt = o.number("minimumSignificantDigits", 1.0, 21.0)?;
        let max_sd_opt = o.number("maximumSignificantDigits", 1.0, 21.0)?;
        let (default_min, default_max) = match style.as_str() {
            "currency" => {
                let digits = currency_digits(currency.as_deref().unwrap_or("USD"));
                (digits, digits)
            }
            "percent" => (0, 0),
            _ => (0, 3),
        };
        let sig = if min_sd_opt.is_some() || max_sd_opt.is_some() {
            let min = min_sd_opt.unwrap_or(1);
            let max = max_sd_opt.unwrap_or(21);
            if min > max {
                return Err(range_error(
                    "maximumSignificantDigits value is out of range.",
                ));
            }
            Some((min, max))
        } else {
            None
        };
        let (min_fd, max_fd) = match (min_fd_opt, max_fd_opt) {
            (None, None) => (default_min, default_max),
            (Some(min), None) => (min, min.max(default_max)),
            (None, Some(max)) => (default_min.min(max), max),
            (Some(min), Some(max)) => {
                if min > max {
                    return Err(range_error("maximumFractionDigits value is out of range."));
                }
                (min, max)
            }
        };
        let grouping = match o.raw("useGrouping")? {
            Value::Undefined => true,
            Value::Boolean(flag) => flag,
            Value::String(text) => text != "false",
            other => is_truthy(&other),
        };
        let explicit_digits = sig.is_some() || min_fd_opt.is_some() || max_fd_opt.is_some();
        Ok(NumberFormatState {
            locale,
            style,
            currency,
            currency_display,
            unit,
            unit_display,
            mode: Mode {
                min_int,
                min_fd,
                max_fd,
                sig,
            },
            explicit_digits,
            grouping,
            compact: notation == "compact",
            compact_long: compact_display == "long",
            sign_display,
            bound: OnceLock::new(),
        })
    }

    /// The number's own parts (digits, separators, compact suffix) and
    /// whether it rendered as exactly zero or as exactly one.
    fn number_parts(&self, abs: f64) -> (Vec<Part>, bool, bool) {
        let shift = if self.style == "percent" { 2 } else { 0 };
        let mut parts = Vec::new();
        let mut suffix: Option<(&str, &str)> = None;
        let (int, frac);
        if self.compact && !self.explicit_digits {
            let mut group = if abs >= 1000.0 {
                ((abs.log10() / 3.0).floor() as i32).clamp(0, 4)
            } else {
                0
            };
            let rendered = loop {
                let shifted = shift - 3 * group;
                let (all, int_len) = digits_of(abs, shifted);
                let mode = Mode {
                    min_int: 1,
                    min_fd: 0,
                    max_fd: 0,
                    sig: if int_len >= 2 || all.is_empty() {
                        None
                    } else {
                        Some((1, 2))
                    },
                };
                let (i, f) = render(abs, shifted, mode);
                if i.len() >= 4 && group < 4 {
                    group += 1;
                    continue;
                }
                break (i, f);
            };
            (int, frac) = rendered;
            if group > 0 {
                let names = [
                    ("K", " thousand"),
                    ("M", " million"),
                    ("B", " billion"),
                    ("T", " trillion"),
                ];
                suffix = Some(names[group as usize - 1]);
            }
        } else if self.compact {
            let group = if abs >= 1000.0 {
                ((abs.log10() / 3.0).floor() as i32).clamp(0, 4)
            } else {
                0
            };
            (int, frac) = render(abs, shift - 3 * group, self.mode);
            if group > 0 {
                let names = [
                    ("K", " thousand"),
                    ("M", " million"),
                    ("B", " billion"),
                    ("T", " trillion"),
                ];
                suffix = Some(names[group as usize - 1]);
            }
        } else {
            (int, frac) = render(abs, shift, self.mode);
        }
        let zero = int.iter().chain(frac.iter()).all(|d| *d == 0);
        let one = int == [1] && frac.is_empty();
        grouped_parts(
            &int,
            self.grouping && !(self.compact && int.len() < 5),
            &mut parts,
        );
        if !frac.is_empty() {
            parts.push(("decimal", ".".into()));
            parts.push(("fraction", digit_string(&frac)));
        }
        if let Some((short, long)) = suffix {
            if self.compact_long {
                parts.push(("literal", " ".into()));
                parts.push(("compact", long[1..].into()));
            } else {
                parts.push(("compact", short.into()));
            }
        }
        (parts, zero, one)
    }

    fn format_parts(&self, x: f64) -> Vec<Part> {
        let negative = x.is_sign_negative() && !x.is_nan();
        let (body, zero, one) = if x.is_nan() {
            (vec![("nan", "NaN".to_owned())], false, false)
        } else if x.is_infinite() {
            (vec![("infinity", "∞".to_owned())], false, false)
        } else {
            self.number_parts(x.abs())
        };
        let sign: Option<Part> = match self.sign_display.as_str() {
            "never" => None,
            "always" => Some(if negative {
                ("minusSign", "-".into())
            } else {
                ("plusSign", "+".into())
            }),
            "exceptZero" if zero || x.is_nan() => None,
            "exceptZero" => Some(if negative {
                ("minusSign", "-".into())
            } else {
                ("plusSign", "+".into())
            }),
            "negative" if negative && !zero => Some(("minusSign", "-".into())),
            "negative" => None,
            _ if negative => Some(("minusSign", "-".into())),
            _ => None,
        };
        let mut out: Vec<Part> = Vec::new();
        let nbsp = || ("literal", "\u{a0}".to_owned());
        match self.style.as_str() {
            "percent" => {
                out.extend(sign);
                out.extend(body);
                out.push(("percentSign", "%".into()));
            }
            "currency" => {
                let code = self.currency.clone().unwrap_or_default();
                out.extend(sign);
                match self.currency_display.as_str() {
                    "name" => {
                        out.extend(body);
                        out.push(("literal", " ".into()));
                        out.push(("currency", currency_name(&code).unwrap_or(&code).to_owned()));
                    }
                    "code" => {
                        out.push(("currency", code));
                        out.push(nbsp());
                        out.extend(body);
                    }
                    _ => match currency_symbol(&code) {
                        Some(symbol) => {
                            out.push(("currency", symbol.into()));
                            out.extend(body);
                        }
                        None => {
                            out.push(("currency", code));
                            out.push(nbsp());
                            out.extend(body);
                        }
                    },
                }
            }
            "unit" => {
                let name = self.unit.clone().unwrap_or_default();
                let (_, short, long, spaced) = UNITS
                    .iter()
                    .find(|(id, ..)| *id == name)
                    .copied()
                    .unwrap_or(("", "", "", true));
                out.extend(sign);
                out.extend(body);
                match self.unit_display.as_str() {
                    "long" => {
                        out.push(("literal", " ".into()));
                        let plural = if one {
                            long.to_owned()
                        } else if let Some(rest) = long.strip_prefix("degree ") {
                            format!("degrees {rest}")
                        } else if let Some((a, b)) = long.split_once(" per ") {
                            format!("{a}s per {b}")
                        } else if long == "percent" {
                            long.to_owned()
                        } else {
                            format!("{long}s")
                        };
                        out.push(("unit", plural));
                    }
                    display => {
                        if spaced && display != "narrow" {
                            out.push(("literal", " ".into()));
                        }
                        out.push(("unit", short.to_owned()));
                    }
                }
            }
            _ => {
                out.extend(sign);
                out.extend(body);
            }
        }
        out
    }
}

fn number_arg(args: &[Value]) -> f64 {
    to_number(&arg(args, 0))
}

fn number_format_class() -> Function {
    class::<NumberFormatState>(
        "NumberFormat",
        |args| NumberFormatState::new(args.first(), args.get(1)),
        |prototype| {
            bound_getter::<NumberFormatState>(
                prototype,
                "NumberFormat",
                "format",
                |s| &s.bound,
                |s, args| Ok(Value::String(join_parts(&s.format_parts(number_arg(args))))),
            );
            method(
                prototype,
                "formatToParts",
                Arc::new(|args| {
                    let state = this_state::<NumberFormatState>("NumberFormat")?;
                    Ok(parts_value(state.format_parts(number_arg(args))))
                }),
            );
            method(
                prototype,
                "resolvedOptions",
                Arc::new(|_| {
                    let s = this_state::<NumberFormatState>("NumberFormat")?;
                    let o = Object::new();
                    let text = |k: &str, v: &str| o.set(k, Value::String(v.into()));
                    text("locale", &s.locale);
                    text("numberingSystem", "latn");
                    text("style", &s.style);
                    if let Some(c) = &s.currency {
                        text("currency", c);
                        text("currencyDisplay", &s.currency_display);
                        text("currencySign", "standard");
                    }
                    if let Some(u) = &s.unit {
                        text("unit", u);
                        text("unitDisplay", &s.unit_display);
                    }
                    o.set("minimumIntegerDigits", Value::Number(s.mode.min_int as f64));
                    match s.mode.sig {
                        Some((min, max)) => {
                            o.set("minimumSignificantDigits", Value::Number(min as f64));
                            o.set("maximumSignificantDigits", Value::Number(max as f64));
                        }
                        None => {
                            o.set("minimumFractionDigits", Value::Number(s.mode.min_fd as f64));
                            o.set("maximumFractionDigits", Value::Number(s.mode.max_fd as f64));
                        }
                    }
                    if s.grouping {
                        text("useGrouping", "auto");
                    } else {
                        o.set("useGrouping", Value::Boolean(false));
                    }
                    text("notation", if s.compact { "compact" } else { "standard" });
                    if s.compact {
                        text(
                            "compactDisplay",
                            if s.compact_long { "long" } else { "short" },
                        );
                    }
                    text("signDisplay", &s.sign_display);
                    Ok(Value::Object(o))
                }),
            );
        },
    )
}

/// `Number.prototype.toLocaleString(locales, options)`.
pub(super) fn number_to_locale_string(number: f64, args: &[Value]) -> JsResult<Value> {
    let state = NumberFormatState::new(args.first(), args.get(1))?;
    Ok(Value::String(join_parts(&state.format_parts(number))))
}

// ---------------------------------------------------------------------------
// Intl.DateTimeFormat
// ---------------------------------------------------------------------------

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const WEEKDAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

struct DateTimeFormatState {
    locale: String,
    time_zone: String,
    weekday: Option<String>,
    year: Option<String>,
    month: Option<String>,
    day: Option<String>,
    hour: Option<String>,
    minute: Option<String>,
    second: Option<String>,
    fractional: Option<usize>,
    /// One of `h11`, `h12`, `h23`, `h24`; meaningful when `hour` is set.
    hour_cycle: &'static str,
    time_zone_name: Option<String>,
    date_style: Option<String>,
    time_style: Option<String>,
    bound: OnceLock<Function>,
}

fn pad2(value: i64) -> String {
    format!("{value:02}")
}

impl DateTimeFormatState {
    /// `required`/`defaults` follow ECMA-402 `ToDateTimeOptions`.
    fn new(
        locales: Option<&Value>,
        options: Option<&Value>,
        required: &str,
        defaults: &str,
    ) -> JsResult<Self> {
        let locale = resolve_locale(locales)?;
        let o = Opts::new(options)?;
        let text = |key: &str, allowed: &[&str]| o.string(key, allowed);
        let weekday = text("weekday", &["narrow", "short", "long"])?;
        let mut year = text("year", &["2-digit", "numeric"])?;
        let mut month = text("month", &["2-digit", "numeric", "narrow", "short", "long"])?;
        let mut day = text("day", &["2-digit", "numeric"])?;
        let mut hour = text("hour", &["2-digit", "numeric"])?;
        let mut minute = text("minute", &["2-digit", "numeric"])?;
        let mut second = text("second", &["2-digit", "numeric"])?;
        let fractional = o.number("fractionalSecondDigits", 1.0, 3.0)?;
        let mut time_zone_name = text(
            "timeZoneName",
            &[
                "short",
                "long",
                "shortOffset",
                "longOffset",
                "shortGeneric",
                "longGeneric",
            ],
        )?;
        let hour12 = o.boolean("hour12")?;
        let hour_cycle_opt = text("hourCycle", &["h11", "h12", "h23", "h24"])?;
        let zone = match o.raw("timeZone")? {
            Value::Undefined => "UTC".to_owned(),
            value => {
                let name = to_js_string(&value);
                let valid = !name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "_/+-:".contains(c));
                if !valid {
                    return Err(range_error(&format!("Invalid time zone specified: {name}")));
                }
                match name.to_ascii_uppercase().as_str() {
                    "UTC" | "GMT" | "ETC/UTC" | "ETC/GMT" => "UTC".to_owned(),
                    _ => name,
                }
            }
        };
        let date_style = text("dateStyle", &["full", "long", "medium", "short"])?;
        let time_style = text("timeStyle", &["full", "long", "medium", "short"])?;
        let has_component = weekday.is_some()
            || year.is_some()
            || month.is_some()
            || day.is_some()
            || hour.is_some()
            || minute.is_some()
            || second.is_some()
            || fractional.is_some()
            || time_zone_name.is_some();
        if (date_style.is_some() || time_style.is_some()) && has_component {
            return Err(type_error(
                "Can't set option when dateStyle or timeStyle is used",
            ));
        }
        let mut weekday = weekday;
        // Expand styles into component fields.
        if let Some(style) = &date_style {
            match style.as_str() {
                "full" => {
                    weekday = Some("long".into());
                    month = Some("long".into());
                }
                "long" => month = Some("long".into()),
                "medium" => month = Some("short".into()),
                _ => month = Some("numeric".into()),
            }
            day = Some("numeric".into());
            year = Some(
                if style == "short" {
                    "2-digit"
                } else {
                    "numeric"
                }
                .into(),
            );
        }
        if let Some(style) = &time_style {
            hour = Some("numeric".into());
            minute = Some("2-digit".into());
            if style != "short" {
                second = Some("2-digit".into());
            }
            match style.as_str() {
                "full" => time_zone_name = Some("long".into()),
                "long" => time_zone_name = Some("short".into()),
                _ => {}
            }
        } else if date_style.is_none() {
            let needs_date =
                weekday.is_none() && year.is_none() && month.is_none() && day.is_none();
            let needs_time =
                hour.is_none() && minute.is_none() && second.is_none() && fractional.is_none();
            let mut need_defaults = true;
            if (required == "date" || required == "any") && !needs_date {
                need_defaults = false;
            }
            if (required == "time" || required == "any") && !needs_time {
                need_defaults = false;
            }
            if need_defaults && (defaults == "date" || defaults == "all") {
                year = Some("numeric".into());
                month = Some("numeric".into());
                day = Some("numeric".into());
            }
            if need_defaults && (defaults == "time" || defaults == "all") {
                hour = Some("numeric".into());
                minute = Some("numeric".into());
                second = Some("numeric".into());
            }
        }
        let hour_cycle = match (hour12, hour_cycle_opt.as_deref()) {
            (Some(true), _) => "h12",
            (Some(false), _) => "h23",
            (None, Some("h11")) => "h11",
            (None, Some("h23")) => "h23",
            (None, Some("h24")) => "h24",
            _ => "h12",
        };
        Ok(DateTimeFormatState {
            locale,
            time_zone: zone,
            weekday,
            year,
            month,
            day,
            hour,
            minute,
            second,
            fractional,
            hour_cycle,
            time_zone_name,
            date_style,
            time_style,
            bound: OnceLock::new(),
        })
    }

    fn format_parts(&self, time: f64) -> JsResult<Vec<Part>> {
        if !time.is_finite() || time.abs() > 8.64e15 {
            return Err(range_error("Invalid time value"));
        }
        let f: Fields = fields(time.trunc());
        let mut out: Vec<Part> = Vec::new();
        let literal = |out: &mut Vec<Part>, text: &str| out.push(("literal", text.to_owned()));
        let year_text = |style: &str| {
            if style == "2-digit" {
                pad2(f.year.rem_euclid(100))
            } else {
                f.year.to_string()
            }
        };
        let num = |style: &str, value: i64| {
            if style == "2-digit" {
                pad2(value)
            } else {
                value.to_string()
            }
        };
        // Date.
        let textual = matches!(self.month.as_deref(), Some("long" | "short" | "narrow"));
        let has_date = self.weekday.is_some()
            || self.year.is_some()
            || self.month.is_some()
            || self.day.is_some();
        if has_date {
            if let Some(style) = &self.weekday {
                let name = WEEKDAYS[f.weekday as usize];
                out.push((
                    "weekday",
                    match style.as_str() {
                        "long" => name.to_owned(),
                        "short" => name[..3].to_owned(),
                        _ => name[..1].to_owned(),
                    },
                ));
                if self.month.is_some() || self.day.is_some() || self.year.is_some() {
                    literal(&mut out, ", ");
                }
            }
            if textual {
                let style = self.month.as_deref().unwrap_or("long");
                let name = MONTHS[f.month as usize];
                out.push((
                    "month",
                    match style {
                        "long" => name.to_owned(),
                        "short" => name[..3].to_owned(),
                        _ => name[..1].to_owned(),
                    },
                ));
                if let Some(style) = &self.day {
                    literal(&mut out, " ");
                    out.push(("day", num(style, f.day)));
                }
                if let Some(style) = &self.year {
                    literal(&mut out, if self.day.is_some() { ", " } else { " " });
                    out.push(("year", year_text(style)));
                }
            } else {
                let mut first = true;
                let mut push =
                    |out: &mut Vec<Part>, kind: &'static str, text: String, sep: &str| {
                        if !first {
                            out.push(("literal", sep.to_owned()));
                        }
                        first = false;
                        out.push((kind, text));
                    };
                let separator = if self.month.is_some() { "/" } else { " " };
                if let Some(style) = &self.month {
                    push(&mut out, "month", num(style, f.month + 1), separator);
                }
                if let Some(style) = &self.day {
                    push(&mut out, "day", num(style, f.day), separator);
                }
                if let Some(style) = &self.year {
                    push(&mut out, "year", year_text(style), separator);
                }
            }
        }
        // Time.
        let has_time = self.hour.is_some()
            || self.minute.is_some()
            || self.second.is_some()
            || self.fractional.is_some();
        if has_time {
            if has_date {
                let long = matches!(self.month.as_deref(), Some("long"));
                literal(&mut out, if long { " at " } else { ", " });
            }
            let twelve = matches!(self.hour_cycle, "h12" | "h11");
            let mut wrote = false;
            if let Some(style) = &self.hour {
                let mut hour = f.hours;
                match self.hour_cycle {
                    "h12" => hour = if hour % 12 == 0 { 12 } else { hour % 12 },
                    "h11" => hour %= 12,
                    "h24" if hour == 0 => hour = 24,
                    _ => {}
                }
                let text = if twelve && style != "2-digit" {
                    hour.to_string()
                } else {
                    pad2(hour)
                };
                out.push(("hour", text));
                wrote = true;
            }
            if let Some(style) = &self.minute {
                if wrote {
                    literal(&mut out, ":");
                }
                let text = if wrote || style == "2-digit" {
                    pad2(f.minutes)
                } else {
                    f.minutes.to_string()
                };
                out.push(("minute", text));
                wrote = true;
            }
            if let Some(style) = &self.second {
                if wrote {
                    literal(&mut out, ":");
                }
                let text = if wrote || style == "2-digit" {
                    pad2(f.seconds)
                } else {
                    f.seconds.to_string()
                };
                out.push(("second", text));
                wrote = true;
            }
            if let Some(digits) = self.fractional {
                if wrote {
                    literal(&mut out, ".");
                }
                let text = format!("{:03}", f.millis);
                out.push(("fractionalSecond", text[..digits].to_owned()));
            }
            if self.hour.is_some() && twelve {
                literal(&mut out, " ");
                out.push(("dayPeriod", if f.hours < 12 { "AM" } else { "PM" }.into()));
            }
        }
        if let Some(style) = &self.time_zone_name {
            if !out.is_empty() {
                literal(&mut out, " ");
            }
            let name = match style.as_str() {
                "long" | "longGeneric" => "Coordinated Universal Time",
                "shortOffset" | "longOffset" => "GMT",
                _ => "UTC",
            };
            out.push(("timeZoneName", name.into()));
        }
        Ok(out)
    }
}

/// A `Date` argument, or the current time for `undefined`.
fn time_arg(value: &Value) -> f64 {
    match value {
        Value::Undefined => now(),
        Value::Object(object) => match object.get_own(SLOT) {
            Some(Value::Number(time)) => time,
            _ => to_number(value),
        },
        other => to_number(other),
    }
}

fn date_time_format_class() -> Function {
    class::<DateTimeFormatState>(
        "DateTimeFormat",
        |args| DateTimeFormatState::new(args.first(), args.get(1), "any", "date"),
        |prototype| {
            bound_getter::<DateTimeFormatState>(
                prototype,
                "DateTimeFormat",
                "format",
                |s| &s.bound,
                |s, args| {
                    Ok(Value::String(join_parts(
                        &s.format_parts(time_arg(&arg(args, 0)))?,
                    )))
                },
            );
            method(
                prototype,
                "formatToParts",
                Arc::new(|args| {
                    let state = this_state::<DateTimeFormatState>("DateTimeFormat")?;
                    Ok(parts_value(state.format_parts(time_arg(&arg(args, 0)))?))
                }),
            );
            method(
                prototype,
                "resolvedOptions",
                Arc::new(|_| {
                    let s = this_state::<DateTimeFormatState>("DateTimeFormat")?;
                    let o = Object::new();
                    let text = |k: &str, v: &str| o.set(k, Value::String(v.into()));
                    text("locale", &s.locale);
                    text("calendar", "gregory");
                    text("numberingSystem", "latn");
                    text("timeZone", &s.time_zone);
                    if s.hour.is_some() {
                        text("hourCycle", s.hour_cycle);
                        o.set(
                            "hour12",
                            Value::Boolean(matches!(s.hour_cycle, "h12" | "h11")),
                        );
                    }
                    let two = s.hour.is_some();
                    let minute = s
                        .minute
                        .as_ref()
                        .map(|m| if two { "2-digit".to_owned() } else { m.clone() });
                    let second = s.second.as_ref().map(|m| {
                        if s.minute.is_some() {
                            "2-digit".to_owned()
                        } else {
                            m.clone()
                        }
                    });
                    for (key, value) in [
                        ("weekday", &s.weekday),
                        ("year", &s.year),
                        ("month", &s.month),
                        ("day", &s.day),
                        ("hour", &s.hour),
                        ("minute", &minute),
                        ("second", &second),
                        ("timeZoneName", &s.time_zone_name),
                        ("dateStyle", &s.date_style),
                        ("timeStyle", &s.time_style),
                    ] {
                        if let Some(value) = value {
                            // Styles are reported as styles, not as components.
                            if (s.date_style.is_some() || s.time_style.is_some())
                                && !matches!(key, "dateStyle" | "timeStyle")
                            {
                                continue;
                            }
                            text(key, value);
                        }
                    }
                    if let Some(digits) = s.fractional {
                        o.set("fractionalSecondDigits", Value::Number(digits as f64));
                    }
                    Ok(Value::Object(o))
                }),
            );
        },
    )
}

/// Backs `Date.prototype.toLocale{,Date,Time}String(locales, options)`.
pub(super) fn date_to_locale(
    time: f64,
    args: &[Value],
    required: &str,
    defaults: &str,
) -> JsResult<Value> {
    let state = DateTimeFormatState::new(args.first(), args.get(1), required, defaults)?;
    Ok(Value::String(join_parts(&state.format_parts(time)?)))
}

// ---------------------------------------------------------------------------
// Intl.PluralRules
// ---------------------------------------------------------------------------

struct PluralRulesState {
    locale: String,
    ordinal: bool,
}

impl PluralRulesState {
    fn select(&self, n: f64) -> &'static str {
        if !n.is_finite() {
            return "other";
        }
        let n = n.abs();
        if self.ordinal {
            if n.fract() != 0.0 {
                return "other";
            }
            let n = n % 100.0;
            return match (n % 10.0, n) {
                (1.0, v) if v != 11.0 => "one",
                (2.0, v) if v != 12.0 => "two",
                (3.0, v) if v != 13.0 => "few",
                _ => "other",
            };
        }
        if n == 1.0 { "one" } else { "other" }
    }
}

fn plural_rules_class() -> Function {
    class::<PluralRulesState>(
        "PluralRules",
        |args| {
            let locale = resolve_locale(args.first())?;
            let o = Opts::new(args.get(1))?;
            let kind = o.string("type", &["cardinal", "ordinal"])?;
            Ok(PluralRulesState {
                locale,
                ordinal: kind.as_deref() == Some("ordinal"),
            })
        },
        |prototype| {
            method(
                prototype,
                "select",
                Arc::new(|args| {
                    let state = this_state::<PluralRulesState>("PluralRules")?;
                    Ok(Value::String(state.select(number_arg(args)).into()))
                }),
            );
            method(
                prototype,
                "resolvedOptions",
                Arc::new(|_| {
                    let s = this_state::<PluralRulesState>("PluralRules")?;
                    let o = Object::new();
                    o.set("locale", Value::String(s.locale.clone()));
                    o.set(
                        "type",
                        Value::String(if s.ordinal { "ordinal" } else { "cardinal" }.into()),
                    );
                    o.set("minimumIntegerDigits", Value::Number(1.0));
                    o.set("minimumFractionDigits", Value::Number(0.0));
                    o.set("maximumFractionDigits", Value::Number(3.0));
                    let categories: Vec<&str> = if s.ordinal {
                        vec!["few", "one", "two", "other"]
                    } else {
                        vec!["one", "other"]
                    };
                    o.set(
                        "pluralCategories",
                        strings_value(categories.into_iter().map(String::from).collect()),
                    );
                    Ok(Value::Object(o))
                }),
            );
        },
    )
}

// ---------------------------------------------------------------------------
// Intl.Collator
// ---------------------------------------------------------------------------

struct CollatorState {
    locale: String,
    sensitivity: String,
    numeric: bool,
    upper_first: bool,
    ignore_punctuation: bool,
    bound: OnceLock<Function>,
}

const ACCENTED: &[(char, &str)] = &[
    ('a', "àáâãäåāăą"),
    ('c', "çćĉċč"),
    ('d', "ďđ"),
    ('e', "èéêëēĕėęě"),
    ('g', "ĝğġģ"),
    ('i', "ìíîïĩīĭįı"),
    ('l', "ĺļľłŀ"),
    ('n', "ñńņň"),
    ('o', "òóôõöøōŏő"),
    ('r', "ŕŗř"),
    ('s', "śŝşš"),
    ('t', "ţťŧ"),
    ('u', "ùúûüũūŭůűų"),
    ('y', "ýÿŷ"),
    ('z', "źżž"),
];

/// One collation element: primary class and weight, accent, and case.
struct Element {
    class: u8,
    base: char,
    /// Digits of a numeric run (leading zeros removed) when `numeric`.
    number: Option<String>,
    accent: u32,
    upper: bool,
}

fn elements_of(text: &str, numeric: bool, ignore_punctuation: bool) -> Vec<Element> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        index += 1;
        if numeric && c.is_ascii_digit() {
            let mut run = String::from(c);
            while index < chars.len() && chars[index].is_ascii_digit() {
                run.push(chars[index]);
                index += 1;
            }
            let trimmed = run.trim_start_matches('0');
            out.push(Element {
                class: 1,
                base: '0',
                number: Some(trimmed.to_owned()),
                accent: 0,
                upper: false,
            });
            continue;
        }
        let upper = c.is_uppercase();
        let lower = c.to_lowercase().next().unwrap_or(c);
        let (base, accent) = ACCENTED
            .iter()
            .find(|(_, set)| set.contains(lower))
            .map(|(base, _)| (*base, lower as u32))
            .unwrap_or((lower, 0));
        let class = if c.is_ascii_digit() || c.is_numeric() {
            1
        } else if c.is_alphabetic() {
            2
        } else {
            0
        };
        if class == 0 && ignore_punctuation {
            continue;
        }
        out.push(Element {
            class,
            base,
            number: None,
            accent,
            upper,
        });
    }
    out
}

impl CollatorState {
    fn compare(&self, a: &str, b: &str) -> Ordering {
        let x = elements_of(a, self.numeric, self.ignore_punctuation);
        let y = elements_of(b, self.numeric, self.ignore_punctuation);
        let primary = |l: &Element, r: &Element| {
            l.class
                .cmp(&r.class)
                .then_with(|| match (&l.number, &r.number) {
                    (Some(p), Some(q)) => p.len().cmp(&q.len()).then_with(|| p.cmp(q)),
                    _ => l.base.cmp(&r.base),
                })
        };
        let order = x
            .iter()
            .zip(&y)
            .map(|(l, r)| primary(l, r))
            .find(|o| o.is_ne())
            .unwrap_or_else(|| x.len().cmp(&y.len()));
        if order.is_ne() {
            return order;
        }
        let accents = matches!(self.sensitivity.as_str(), "accent" | "variant");
        let case = matches!(self.sensitivity.as_str(), "case" | "variant");
        if accents {
            let order = x
                .iter()
                .zip(&y)
                .map(|(l, r)| l.accent.cmp(&r.accent))
                .find(|o| o.is_ne());
            if let Some(order) = order {
                return order;
            }
        }
        if case {
            let order = x
                .iter()
                .zip(&y)
                .map(|(l, r)| l.upper.cmp(&r.upper))
                .find(|o| o.is_ne());
            if let Some(order) = order {
                return if self.upper_first {
                    order.reverse()
                } else {
                    order
                };
            }
        }
        Ordering::Equal
    }

    fn new(locales: Option<&Value>, options: Option<&Value>) -> JsResult<Self> {
        let locale = resolve_locale(locales)?;
        let o = Opts::new(options)?;
        o.string("usage", &["sort", "search"])?;
        let sensitivity = o
            .string("sensitivity", &["base", "accent", "case", "variant"])?
            .unwrap_or_else(|| "variant".into());
        let case_first = o.string("caseFirst", &["upper", "lower", "false"])?;
        Ok(CollatorState {
            locale,
            sensitivity,
            numeric: o.boolean("numeric")?.unwrap_or(false),
            upper_first: case_first.as_deref() == Some("upper"),
            ignore_punctuation: o.boolean("ignorePunctuation")?.unwrap_or(false),
            bound: OnceLock::new(),
        })
    }
}

fn ordering_value(order: Ordering) -> Value {
    Value::Number(match order {
        Ordering::Less => -1.0,
        Ordering::Equal => 0.0,
        Ordering::Greater => 1.0,
    })
}

fn collator_class() -> Function {
    class::<CollatorState>(
        "Collator",
        |args| CollatorState::new(args.first(), args.get(1)),
        |prototype| {
            bound_getter::<CollatorState>(
                prototype,
                "Collator",
                "compare",
                |s| &s.bound,
                |s, args| {
                    let a = to_js_string(&arg(args, 0));
                    let b = to_js_string(&arg(args, 1));
                    Ok(ordering_value(s.compare(&a, &b)))
                },
            );
            method(
                prototype,
                "resolvedOptions",
                Arc::new(|_| {
                    let s = this_state::<CollatorState>("Collator")?;
                    let o = Object::new();
                    o.set("locale", Value::String(s.locale.clone()));
                    o.set("usage", Value::String("sort".into()));
                    o.set("sensitivity", Value::String(s.sensitivity.clone()));
                    o.set("ignorePunctuation", Value::Boolean(s.ignore_punctuation));
                    o.set("collation", Value::String("default".into()));
                    o.set("numeric", Value::Boolean(s.numeric));
                    o.set(
                        "caseFirst",
                        Value::String(if s.upper_first { "upper" } else { "false" }.into()),
                    );
                    Ok(Value::Object(o))
                }),
            );
        },
    )
}

/// Backs `String.prototype.localeCompare(that, locales, options)`.
pub(super) fn locale_compare(
    this: &str,
    that: &str,
    locales: Option<&Value>,
    options: Option<&Value>,
) -> JsResult<Value> {
    let state = CollatorState::new(locales, options)?;
    Ok(ordering_value(state.compare(this, that)))
}

// ---------------------------------------------------------------------------
// Intl.RelativeTimeFormat
// ---------------------------------------------------------------------------

struct RelativeTimeFormatState {
    locale: String,
    style: String,
    numeric: String,
}

impl RelativeTimeFormatState {
    fn format_parts(&self, value: f64, unit: &str) -> JsResult<Vec<Part>> {
        let singular = unit.strip_suffix('s').unwrap_or(unit);
        const UNIT_NAMES: [&str; 8] = [
            "second", "minute", "hour", "day", "week", "month", "quarter", "year",
        ];
        if !UNIT_NAMES.contains(&singular) {
            return Err(range_error(&format!(
                "Invalid unit argument for format() '{unit}'"
            )));
        }
        if !value.is_finite() {
            return Err(range_error(
                "Value need to be finite number for Intl.RelativeTimeFormat.prototype.format()",
            ));
        }
        if self.numeric == "auto" && (value == 0.0 || value.abs() == 1.0) {
            let step = if value == 0.0 {
                0
            } else if value > 0.0 {
                1
            } else {
                -1
            };
            let text = match (singular, step) {
                ("second", 0) => Some("now"),
                ("day", -1) => Some("yesterday"),
                ("day", 0) => Some("today"),
                ("day", 1) => Some("tomorrow"),
                ("minute", 0) => Some("this minute"),
                ("hour", 0) => Some("this hour"),
                ("week" | "month" | "quarter" | "year", _) => {
                    let word = match (singular, self.style.as_str()) {
                        ("week", "long") => "week",
                        ("week", _) => "wk.",
                        ("month", "long") => "month",
                        ("month", _) => "mo.",
                        ("quarter", "long") => "quarter",
                        ("quarter", _) => "qtr.",
                        ("year", "long") => "year",
                        _ => "yr.",
                    };
                    let prefix = match step {
                        -1 => "last ",
                        0 => "this ",
                        _ => "next ",
                    };
                    return Ok(vec![("literal", format!("{prefix}{word}"))]);
                }
                _ => None,
            };
            if let Some(text) = text {
                return Ok(vec![("literal", text.into())]);
            }
        }
        let past = value.is_sign_negative();
        let amount = value.abs();
        let number = NumberFormatState::new(None, None)?;
        let mut parts: Vec<Part> = if past {
            Vec::new()
        } else {
            vec![("literal", "in ".into())]
        };
        let digits: Vec<Part> = number.format_parts(amount);
        let unit_text = unit_word(singular, &self.style, amount == 1.0);
        let unit_text = if past {
            format!(" {unit_text} ago")
        } else {
            format!(" {unit_text}")
        };
        parts.extend(digits);
        parts.push(("literal", unit_text));
        // Tag the number pieces with their unit as `formatToParts` requires.
        Ok(parts)
    }
}

fn unit_word(singular: &str, style: &str, one: bool) -> String {
    if style == "long" {
        return if one {
            singular.to_owned()
        } else {
            format!("{singular}s")
        };
    }
    match singular {
        "second" => "sec.".into(),
        "minute" => "min.".into(),
        "hour" => "hr.".into(),
        "week" => "wk.".into(),
        "month" => "mo.".into(),
        "year" => "yr.".into(),
        "quarter" => if one { "qtr." } else { "qtrs." }.into(),
        other => {
            if one {
                other.to_owned()
            } else {
                format!("{other}s")
            }
        }
    }
}

fn relative_time_format_class() -> Function {
    class::<RelativeTimeFormatState>(
        "RelativeTimeFormat",
        |args| {
            let locale = resolve_locale(args.first())?;
            let o = Opts::new(args.get(1))?;
            Ok(RelativeTimeFormatState {
                locale,
                style: o
                    .string("style", &["long", "short", "narrow"])?
                    .unwrap_or_else(|| "long".into()),
                numeric: o
                    .string("numeric", &["always", "auto"])?
                    .unwrap_or_else(|| "always".into()),
            })
        },
        |prototype| {
            method(
                prototype,
                "format",
                Arc::new(|args| {
                    let s = this_state::<RelativeTimeFormatState>("RelativeTimeFormat")?;
                    let parts = s.format_parts(number_arg(args), &to_js_string(&arg(args, 1)))?;
                    Ok(Value::String(join_parts(&parts)))
                }),
            );
            method(
                prototype,
                "formatToParts",
                Arc::new(|args| {
                    let s = this_state::<RelativeTimeFormatState>("RelativeTimeFormat")?;
                    let unit = to_js_string(&arg(args, 1));
                    let parts = s.format_parts(number_arg(args), &unit)?;
                    let singular = unit.strip_suffix('s').unwrap_or(&unit).to_owned();
                    let values = parts
                        .into_iter()
                        .map(|(kind, text)| {
                            let object = Object::new();
                            object.set("type", Value::String(kind.into()));
                            object.set("value", Value::String(text));
                            if kind != "literal" {
                                object.set("unit", Value::String(singular.clone()));
                            }
                            Value::Object(object)
                        })
                        .collect();
                    Ok(array_from_values(values))
                }),
            );
            method(
                prototype,
                "resolvedOptions",
                Arc::new(|_| {
                    let s = this_state::<RelativeTimeFormatState>("RelativeTimeFormat")?;
                    let o = Object::new();
                    o.set("locale", Value::String(s.locale.clone()));
                    o.set("style", Value::String(s.style.clone()));
                    o.set("numeric", Value::String(s.numeric.clone()));
                    o.set("numberingSystem", Value::String("latn".into()));
                    Ok(Value::Object(o))
                }),
            );
        },
    )
}

// ---------------------------------------------------------------------------
// Intl.ListFormat
// ---------------------------------------------------------------------------

struct ListFormatState {
    locale: String,
    kind: String,
    style: String,
}

impl ListFormatState {
    fn format_parts(&self, items: &[String]) -> Vec<Part> {
        // (pair separator, final separator, middle separator) for en.
        let (pair, last, middle): (&str, &str, &str) =
            match (self.kind.as_str(), self.style.as_str()) {
                ("conjunction", "long") => (" and ", ", and ", ", "),
                ("conjunction", "short") => (" & ", ", & ", ", "),
                ("conjunction", _) => (", ", ", ", ", "),
                ("disjunction", _) => (" or ", ", or ", ", "),
                (_, "narrow") => (" ", " ", " "),
                _ => (", ", ", ", ", "),
            };
        let mut parts: Vec<Part> = Vec::new();
        for (index, item) in items.iter().enumerate() {
            if index > 0 {
                let separator = if items.len() == 2 {
                    pair
                } else if index == items.len() - 1 {
                    last
                } else {
                    middle
                };
                parts.push(("literal", separator.to_owned()));
            }
            parts.push(("element", item.clone()));
        }
        parts
    }
}

fn list_items(value: &Value) -> JsResult<Vec<String>> {
    match value {
        Value::Undefined => Ok(Vec::new()),
        Value::Object(_) | Value::Array(_) => elements(value)?
            .iter()
            .map(|item| match item {
                Value::String(text) => Ok(text.clone()),
                _ => Err(type_error(
                    "Iterable yielded a non-String value which is not allowed in Intl.ListFormat",
                )),
            })
            .collect(),
        _ => Err(type_error(
            "Intl.ListFormat.format requires an array of strings",
        )),
    }
}

fn list_format_class() -> Function {
    class::<ListFormatState>(
        "ListFormat",
        |args| {
            let locale = resolve_locale(args.first())?;
            let o = Opts::new(args.get(1))?;
            Ok(ListFormatState {
                locale,
                kind: o
                    .string("type", &["conjunction", "disjunction", "unit"])?
                    .unwrap_or_else(|| "conjunction".into()),
                style: o
                    .string("style", &["long", "short", "narrow"])?
                    .unwrap_or_else(|| "long".into()),
            })
        },
        |prototype| {
            method(
                prototype,
                "format",
                Arc::new(|args| {
                    let s = this_state::<ListFormatState>("ListFormat")?;
                    let items = list_items(&arg(args, 0))?;
                    Ok(Value::String(join_parts(&s.format_parts(&items))))
                }),
            );
            method(
                prototype,
                "formatToParts",
                Arc::new(|args| {
                    let s = this_state::<ListFormatState>("ListFormat")?;
                    let items = list_items(&arg(args, 0))?;
                    Ok(parts_value(s.format_parts(&items)))
                }),
            );
            method(
                prototype,
                "resolvedOptions",
                Arc::new(|_| {
                    let s = this_state::<ListFormatState>("ListFormat")?;
                    let o = Object::new();
                    o.set("locale", Value::String(s.locale.clone()));
                    o.set("type", Value::String(s.kind.clone()));
                    o.set("style", Value::String(s.style.clone()));
                    Ok(Value::Object(o))
                }),
            );
        },
    )
}

// ---------------------------------------------------------------------------
// Intl.Locale
// ---------------------------------------------------------------------------

struct LocaleState {
    /// The full canonical tag, including any extensions.
    tag: String,
    language: String,
    script: Option<String>,
    region: Option<String>,
}

fn locale_class() -> Function {
    class::<LocaleState>(
        "Locale",
        |args| {
            let tag = match args.first() {
                Some(Value::String(text)) => canonicalize_tag(text)?,
                Some(Value::Object(object)) => match object.internal::<LocaleState>() {
                    Some(state) => state.tag.clone(),
                    None => {
                        return Err(type_error(
                            "First argument to Intl.Locale must be a string or Locale",
                        ));
                    }
                },
                _ => {
                    return Err(type_error(
                        "First argument to Intl.Locale constructor can't be empty or missing",
                    ));
                }
            };
            let mut subtags = tag.split('-');
            let language = subtags.next().unwrap_or("en").to_owned();
            let mut script = None;
            let mut region = None;
            for subtag in subtags {
                if subtag.len() == 1 {
                    break;
                }
                if subtag.len() == 4 && subtag.chars().all(|c| c.is_ascii_alphabetic()) {
                    script.get_or_insert(subtag.to_owned());
                } else if subtag.len() == 2 || subtag.chars().all(|c| c.is_ascii_digit()) {
                    region.get_or_insert(subtag.to_owned());
                    break;
                }
            }
            Ok(LocaleState {
                tag,
                language,
                script,
                region,
            })
        },
        |prototype| {
            getter::<LocaleState>(prototype, "Locale", "language", |s| {
                Value::String(s.language.clone())
            });
            getter::<LocaleState>(prototype, "Locale", "script", |s| {
                s.script.clone().map_or(Value::Undefined, Value::String)
            });
            getter::<LocaleState>(prototype, "Locale", "region", |s| {
                s.region.clone().map_or(Value::Undefined, Value::String)
            });
            getter::<LocaleState>(prototype, "Locale", "baseName", |s| {
                let mut name = s.language.clone();
                for part in [&s.script, &s.region].into_iter().flatten() {
                    name.push('-');
                    name.push_str(part);
                }
                Value::String(name)
            });
            method(
                prototype,
                "toString",
                Arc::new(|_| {
                    let s = this_state::<LocaleState>("Locale")?;
                    Ok(Value::String(s.tag.clone()))
                }),
            );
        },
    )
}
