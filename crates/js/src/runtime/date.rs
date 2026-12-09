//! The `Date` constructor and `Date.prototype`.
//!
//! A date is an object inheriting from `Date.prototype` whose hidden
//! `[[DateValue]]` slot holds milliseconds since the Unix epoch (UTC), or
//! `NaN` for an invalid date.
//!
//! Limitations: the local time zone is always UTC, so the local and `UTC`
//! getters agree and `getTimezoneOffset()` is `0`. `Date.parse` accepts the
//! ISO 8601 forms the specification requires plus common
//! `"Tue, 08 Dec 2026 10:00:00 GMT"` / `"Dec 8, 2026 10:00"` spellings;
//! other formats are invalid. The `toLocale*String` methods format through `Intl.DateTimeFormat`
//! (English only, see `intl.rs`).

use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use super::conversions::{to_js_string, to_number, to_primitive};
use super::intrinsics::{range_error, type_error};
use super::{Function, Object, host_this};
use crate::{HostFunction, JsResult, Value};

pub(super) const SLOT: &str = "[[DateValue]]";
const MS_PER_DAY: f64 = 86_400_000.0;
const MAX_TIME: f64 = 8.64e15;
const DAY_NAMES: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTH_NAMES: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// The current time in milliseconds since the epoch.
pub(super) fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as f64)
        .unwrap_or(0.0)
}

/// `TimeClip`: `NaN` outside ±8.64e15 ms, otherwise truncated.
fn time_clip(time: f64) -> f64 {
    if !time.is_finite() || time.abs() > MAX_TIME {
        f64::NAN
    } else {
        time.trunc() + 0.0
    }
}

/// Days since the epoch of a proleptic Gregorian civil date (month 1-12).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The civil date (year, month 1-12, day) of a day count since the epoch.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// `MakeDate(MakeDay(year, month, day), MakeTime(...))` with month 0-11;
/// out-of-range fields carry over as in JavaScript.
fn make_time(fields: [f64; 7]) -> f64 {
    if fields.iter().any(|field| !field.is_finite()) {
        return f64::NAN;
    }
    let [year, month, day, hours, minutes, seconds, millis] = fields.map(f64::trunc);
    let year = year + (month / 12.0).floor();
    let month = month.rem_euclid(12.0);
    if year.abs() > 400_000.0 {
        return f64::NAN;
    }
    let days = days_from_civil(year as i64, month as i64 + 1, 1) as f64 + day - 1.0;
    days * MS_PER_DAY + hours * 3_600_000.0 + minutes * 60_000.0 + seconds * 1000.0 + millis
}

/// The fields of a time value: year, month (0-11), day, hours, minutes,
/// seconds, milliseconds, and weekday (0 = Sunday).
pub(super) struct Fields {
    pub(super) year: i64,
    pub(super) month: i64,
    pub(super) day: i64,
    pub(super) hours: i64,
    pub(super) minutes: i64,
    pub(super) seconds: i64,
    pub(super) millis: i64,
    pub(super) weekday: i64,
}

pub(super) fn fields(time: f64) -> Fields {
    let days = (time / MS_PER_DAY).floor() as i64;
    let in_day = time.rem_euclid(MS_PER_DAY) as i64;
    let (year, month, day) = civil_from_days(days);
    Fields {
        year,
        month: month - 1,
        day,
        hours: in_day / 3_600_000,
        minutes: in_day / 60_000 % 60,
        seconds: in_day / 1000 % 60,
        millis: in_day % 1000,
        weekday: (days + 4).rem_euclid(7),
    }
}

fn digits(text: &str, count: usize) -> Option<i64> {
    (text.len() == count && text.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

/// Parses the ISO 8601 date-time format of ECMAScript §21.4.1.32.
fn parse_iso(text: &str) -> Option<f64> {
    let (date, time) = match text.split_once(['T', 't', ' ']) {
        Some((date, time)) => (date, Some(time)),
        None => (text, None),
    };
    let (sign, unsigned) = match date.as_bytes().first() {
        Some(b'+') => (1, &date[1..]),
        Some(b'-') => (-1, &date[1..]),
        _ => (1, date),
    };
    let mut parts = unsigned.split('-');
    let year_text = parts.next()?;
    let year = if year_text.len() == 6 && sign != 0 {
        sign * digits(year_text, 6)?
    } else if sign == 1 && !date.starts_with('+') {
        digits(year_text, 4)?
    } else {
        return None;
    };
    let month = parts
        .next()
        .map(|text| digits(text, 2))
        .unwrap_or(Some(1))?;
    let day = parts
        .next()
        .map(|text| digits(text, 2))
        .unwrap_or(Some(1))?;
    if parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut fields = [
        year as f64,
        (month - 1) as f64,
        day as f64,
        0.0,
        0.0,
        0.0,
        0.0,
    ];
    let mut offset_minutes = 0.0;
    if let Some(time) = time {
        let (clock, zone) = match time.find(['Z', 'z', '+', '-']) {
            Some(index) => (&time[..index], Some(&time[index..])),
            None => (time, None),
        };
        let (hms, fraction) = match clock.split_once('.') {
            Some((hms, fraction)) => (hms, Some(fraction)),
            None => (clock, None),
        };
        let mut units = hms.split(':');
        fields[3] = digits(units.next()?, 2)? as f64;
        fields[4] = digits(units.next()?, 2)? as f64;
        if let Some(seconds) = units.next() {
            fields[5] = digits(seconds, 2)? as f64;
        }
        if units.next().is_some() || fields[3] > 24.0 || fields[4] > 59.0 || fields[5] > 59.0 {
            return None;
        }
        if let Some(fraction) = fraction {
            if fraction.is_empty() || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            let padded: String = fraction.chars().chain("000".chars()).take(3).collect();
            fields[6] = padded.parse::<f64>().ok()?;
        }
        match zone {
            None | Some("Z" | "z") => {}
            Some(zone) => {
                let sign = if zone.starts_with('-') { -1.0 } else { 1.0 };
                let (hours, minutes) = zone[1..].split_once(':')?;
                offset_minutes =
                    sign * (digits(hours, 2)? as f64 * 60.0 + digits(minutes, 2)? as f64);
            }
        }
    }
    Some(make_time(fields) - offset_minutes * 60_000.0)
}

/// Parses informal spellings such as `"Tue, 08 Dec 2026 10:00:00 GMT"`,
/// `"December 8, 2026"`, or `"12/08/2026 10:00"`.
fn parse_informal(text: &str) -> Option<f64> {
    let mut year = None;
    let mut month = None;
    let mut day = None;
    let mut clock = [0.0; 3];
    let mut offset_minutes = 0.0;
    let mut pm = None;
    for token in text
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|token| !token.is_empty())
    {
        let lower = token.to_ascii_lowercase();
        if let Some(index) = MONTH_NAMES
            .iter()
            .position(|name| lower.starts_with(&name.to_ascii_lowercase()))
            && lower.chars().all(|c| c.is_ascii_alphabetic() || c == '.')
        {
            month = Some(index as f64);
        } else if DAY_NAMES
            .iter()
            .any(|name| lower.starts_with(&name.to_ascii_lowercase()))
            && lower.chars().all(char::is_alphabetic)
        {
        } else if lower == "am" || lower == "pm" {
            pm = Some(lower == "pm");
        } else if token.contains(':') {
            for (slot, part) in clock.iter_mut().zip(token.split(':')) {
                *slot = part.parse().ok()?;
            }
        } else if let Some(zone) = lower
            .strip_prefix("gmt")
            .or_else(|| lower.strip_prefix("utc"))
            .or_else(|| lower.strip_prefix('z').filter(|rest| rest.is_empty()))
            .or_else(|| (lower.starts_with(['+', '-'])).then_some(lower.as_str()))
        {
            if !zone.is_empty() {
                let sign = if zone.starts_with('-') { -1.0 } else { 1.0 };
                let digits: String = zone[1..].chars().filter(char::is_ascii_digit).collect();
                if digits.len() != 4 {
                    return None;
                }
                let value: f64 = digits.parse().ok()?;
                offset_minutes = sign * ((value / 100.0).trunc() * 60.0 + value % 100.0);
            }
        } else if token.contains('/') {
            let parts: Vec<f64> = token
                .split('/')
                .map(|part| part.parse().ok())
                .collect::<Option<_>>()?;
            let [m, d, y] = parts.as_slice() else {
                return None;
            };
            month = Some(m - 1.0);
            day = Some(*d);
            year = Some(*y);
        } else if let Ok(number) = token.parse::<f64>() {
            if day.is_none() && number <= 31.0 {
                day = Some(number);
            } else {
                year = Some(number);
            }
        } else if !lower.starts_with('(') {
            return None;
        }
    }
    let (year, month) = (year?, month?);
    let mut hours = clock[0];
    if let Some(pm) = pm {
        hours = hours % 12.0 + if pm { 12.0 } else { 0.0 };
    }
    let year = if (0.0..50.0).contains(&year) {
        year + 2000.0
    } else if (50.0..100.0).contains(&year) {
        year + 1900.0
    } else {
        year
    };
    Some(
        make_time([
            year,
            month,
            day.unwrap_or(1.0),
            hours,
            clock[1],
            clock[2],
            0.0,
        ]) - offset_minutes * 60_000.0,
    )
}

/// `Date.parse`: milliseconds since the epoch, or `NaN`.
pub(crate) fn parse_date(text: &str) -> f64 {
    let text = text.trim();
    time_clip(
        parse_iso(text)
            .or_else(|| parse_informal(text))
            .unwrap_or(f64::NAN),
    )
}

fn date_prototype() -> Object {
    static PROTOTYPE: OnceLock<Object> = OnceLock::new();
    PROTOTYPE
        .get_or_init(|| {
            let prototype = Object::new();
            install_prototype(&prototype);
            prototype
        })
        .clone()
}

fn new_date(time: f64) -> Value {
    let date = Object::with_prototype(Some(date_prototype()));
    date.set(SLOT, Value::Number(time_clip(time)));
    date.set_enumerable(SLOT, false);
    Value::Object(date)
}

fn this_time() -> JsResult<f64> {
    match host_this() {
        Value::Object(object) => match object.get_own(SLOT) {
            Some(Value::Number(time)) => Ok(time),
            _ => Err(type_error("this is not a Date object.")),
        },
        _ => Err(type_error("this is not a Date object.")),
    }
}

fn set_this_time(time: f64) -> JsResult<Value> {
    let Value::Object(object) = host_this() else {
        return Err(type_error("this is not a Date object."));
    };
    let time = time_clip(time);
    object.set(SLOT, Value::Number(time));
    Ok(Value::Number(time))
}

fn pad(number: i64, width: usize) -> String {
    format!("{number:0width$}")
}

fn iso_string(time: f64) -> JsResult<String> {
    if time.is_nan() {
        return Err(range_error("Invalid time value"));
    }
    let f = fields(time);
    let year = if (0..=9999).contains(&f.year) {
        pad(f.year, 4)
    } else if f.year < 0 {
        format!("-{}", pad(-f.year, 6))
    } else {
        format!("+{}", pad(f.year, 6))
    };
    Ok(format!(
        "{year}-{}-{}T{}:{}:{}.{}Z",
        pad(f.month + 1, 2),
        pad(f.day, 2),
        pad(f.hours, 2),
        pad(f.minutes, 2),
        pad(f.seconds, 2),
        pad(f.millis, 3)
    ))
}

fn date_part(f: &Fields) -> String {
    format!(
        "{} {} {} {}",
        DAY_NAMES[f.weekday as usize],
        MONTH_NAMES[f.month as usize],
        pad(f.day, 2),
        pad(f.year, 4)
    )
}

fn time_part(f: &Fields) -> String {
    format!(
        "{}:{}:{} GMT+0000 (Coordinated Universal Time)",
        pad(f.hours, 2),
        pad(f.minutes, 2),
        pad(f.seconds, 2)
    )
}

fn date_string(time: f64) -> String {
    if time.is_nan() {
        return "Invalid Date".into();
    }
    let f = fields(time);
    format!("{} {}", date_part(&f), time_part(&f))
}

fn argument_number(args: &[Value], index: usize) -> Option<f64> {
    args.get(index).map(to_number)
}

/// Installs the getters, setters, and formatting methods.
fn install_prototype(prototype: &Object) {
    let method = |name: &str, length: usize, body: HostFunction| {
        let function = Function::from_host(name, body);
        function.set_own("length", Value::Number(length as f64));
        prototype.set(name, Value::Function(function));
        prototype.set_enumerable(name, false);
    };
    prototype.set("@@toStringTag", Value::String("Date".into()));
    prototype.set_enumerable("@@toStringTag", false);
    for name in ["getTime", "valueOf"] {
        method(name, 0, Arc::new(|_| Ok(Value::Number(this_time()?))));
    }
    type Getter = fn(&Fields) -> i64;
    let getters: [(&str, Getter); 8] = [
        ("FullYear", |f| f.year),
        ("Month", |f| f.month),
        ("Date", |f| f.day),
        ("Day", |f| f.weekday),
        ("Hours", |f| f.hours),
        ("Minutes", |f| f.minutes),
        ("Seconds", |f| f.seconds),
        ("Milliseconds", |f| f.millis),
    ];
    for (suffix, getter) in getters {
        for prefix in ["get", "getUTC"] {
            method(
                &format!("{prefix}{suffix}"),
                0,
                Arc::new(move |_| {
                    let time = this_time()?;
                    Ok(Value::Number(if time.is_nan() {
                        f64::NAN
                    } else {
                        getter(&fields(time)) as f64
                    }))
                }),
            );
        }
    }
    method(
        "getYear",
        0,
        Arc::new(|_| {
            let time = this_time()?;
            Ok(Value::Number(if time.is_nan() {
                f64::NAN
            } else {
                (fields(time).year - 1900) as f64
            }))
        }),
    );
    method(
        "getTimezoneOffset",
        0,
        Arc::new(|_| {
            let time = this_time()?;
            Ok(Value::Number(if time.is_nan() { f64::NAN } else { 0.0 }))
        }),
    );
    method(
        "setTime",
        1,
        Arc::new(|args| {
            this_time()?;
            set_this_time(argument_number(args, 0).unwrap_or(f64::NAN))
        }),
    );
    // Setters: the field index their first argument replaces, and how many
    // following fields they accept.
    let setters: [(&str, usize, usize); 7] = [
        ("FullYear", 0, 3),
        ("Month", 1, 2),
        ("Date", 2, 1),
        ("Hours", 3, 4),
        ("Minutes", 4, 3),
        ("Seconds", 5, 2),
        ("Milliseconds", 6, 1),
    ];
    for (suffix, first, count) in setters {
        for prefix in ["set", "setUTC"] {
            method(
                &format!("{prefix}{suffix}"),
                count,
                Arc::new(move |args| {
                    let mut time = this_time()?;
                    if time.is_nan() {
                        if first != 0 {
                            return Ok(Value::Number(f64::NAN));
                        }
                        time = 0.0;
                    }
                    let f = fields(time);
                    let mut values = [
                        f.year as f64,
                        f.month as f64,
                        f.day as f64,
                        f.hours as f64,
                        f.minutes as f64,
                        f.seconds as f64,
                        f.millis as f64,
                    ];
                    for offset in 0..count {
                        if offset == 0 || offset < args.len() {
                            values[first + offset] =
                                argument_number(args, offset).unwrap_or(f64::NAN);
                        }
                    }
                    set_this_time(make_time(values))
                }),
            );
        }
    }
    method(
        "toISOString",
        0,
        Arc::new(|_| Ok(Value::String(iso_string(this_time()?)?))),
    );
    method(
        "toJSON",
        1,
        Arc::new(|_| {
            let time = this_time()?;
            Ok(if time.is_finite() {
                Value::String(iso_string(time)?)
            } else {
                Value::Null
            })
        }),
    );
    method(
        "toString",
        0,
        Arc::new(|_| Ok(Value::String(date_string(this_time()?)))),
    );
    method(
        "toDateString",
        0,
        Arc::new(|_| {
            let time = this_time()?;
            Ok(Value::String(if time.is_nan() {
                "Invalid Date".into()
            } else {
                date_part(&fields(time))
            }))
        }),
    );
    method(
        "toTimeString",
        0,
        Arc::new(|_| {
            let time = this_time()?;
            Ok(Value::String(if time.is_nan() {
                "Invalid Date".into()
            } else {
                time_part(&fields(time))
            }))
        }),
    );
    // The locale methods route through `Intl.DateTimeFormat`.
    for (name, required, defaults) in [
        ("toLocaleString", "any", "all"),
        ("toLocaleDateString", "date", "date"),
        ("toLocaleTimeString", "time", "time"),
    ] {
        method(
            name,
            0,
            Arc::new(move |args| {
                let time = this_time()?;
                if time.is_nan() {
                    return Ok(Value::String("Invalid Date".into()));
                }
                super::intl::date_to_locale(time, args, required, defaults)
            }),
        );
    }
    for name in ["toUTCString", "toGMTString"] {
        method(
            name,
            0,
            Arc::new(|_| {
                let time = this_time()?;
                if time.is_nan() {
                    return Ok(Value::String("Invalid Date".into()));
                }
                let f = fields(time);
                Ok(Value::String(format!(
                    "{}, {} {} {} {}:{}:{} GMT",
                    DAY_NAMES[f.weekday as usize],
                    pad(f.day, 2),
                    MONTH_NAMES[f.month as usize],
                    pad(f.year, 4),
                    pad(f.hours, 2),
                    pad(f.minutes, 2),
                    pad(f.seconds, 2)
                )))
            }),
        );
    }
}

/// Milliseconds for `Date.UTC(...)` and multi-argument `new Date(...)`.
fn time_from_components(args: &[Value]) -> f64 {
    let mut values = [f64::NAN, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0];
    for (slot, value) in values.iter_mut().zip(args) {
        *slot = to_number(value);
    }
    if values[0].is_finite() {
        let year = values[0].trunc();
        if (0.0..=99.0).contains(&year) {
            values[0] = 1900.0 + year;
        }
    }
    make_time(values)
}

/// The shared `Date` constructor with `now`, `parse`, and `UTC`.
pub(crate) fn date_constructor() -> Function {
    static CONSTRUCTOR: OnceLock<Function> = OnceLock::new();
    CONSTRUCTOR.get_or_init(build_constructor).clone()
}

fn build_constructor() -> Function {
    let call: HostFunction = Arc::new(|_| Ok(Value::String(date_string(now()))));
    let construct: HostFunction = Arc::new(|args| {
        let time = match args {
            [] => now(),
            [value] => match value {
                Value::Object(object) if object.get_own(SLOT).is_some() => {
                    to_number(&object.get_own(SLOT).unwrap_or(Value::Undefined))
                }
                other => match to_primitive(other) {
                    Value::String(text) => parse_date(&text),
                    primitive => to_number(&primitive),
                },
            },
            _ => time_from_components(args),
        };
        Ok(new_date(time))
    });
    let constructor = Function::from_host_constructor("Date", call, construct);
    constructor.set_own("length", Value::Number(7.0));
    constructor.set_own("prototype", Value::Object(date_prototype()));
    date_prototype().set("constructor", Value::Function(constructor.clone()));
    date_prototype().set_enumerable("constructor", false);
    let statics = |name: &str, length: usize, body: HostFunction| {
        let function = Function::from_host(name, body);
        function.set_own("length", Value::Number(length as f64));
        constructor.set_own(name, Value::Function(function));
    };
    statics("now", 0, Arc::new(|_| Ok(Value::Number(now()))));
    statics(
        "parse",
        1,
        Arc::new(|args| {
            Ok(Value::Number(parse_date(&to_js_string(
                args.first().unwrap_or(&Value::Undefined),
            ))))
        }),
    );
    statics(
        "UTC",
        7,
        Arc::new(|args| Ok(Value::Number(time_clip(time_from_components(args))))),
    );
    constructor
}
