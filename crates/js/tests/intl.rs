//! Regression tests for the `Intl` namespace and the locale methods that
//! route through it (English data only; see `runtime/intl.rs`).

use js::{Value, eval};

fn s(source: &str) -> String {
    match eval(source).unwrap_or_else(|e| panic!("{source}: {e:?}")) {
        Value::String(text) => text,
        other => panic!("{source}: expected string, got {other:?}"),
    }
}

#[test]
fn intl_is_a_global_namespace() {
    assert_eq!(s("typeof Intl"), "object");
    assert_eq!(s("Object.prototype.toString.call(Intl)"), "[object Intl]");
    assert_eq!(s("typeof Intl.NumberFormat"), "function");
}

#[test]
fn number_format_decimal_percent_currency() {
    assert_eq!(
        s("new Intl.NumberFormat('en-US').format(1234567.891)"),
        "1,234,567.891"
    );
    assert_eq!(s("new Intl.NumberFormat().format(0.5)"), "0.5");
    assert_eq!(
        s("new Intl.NumberFormat('en', {maximumFractionDigits: 1}).format(2.25)"),
        "2.3"
    );
    assert_eq!(
        s("new Intl.NumberFormat('en', {minimumFractionDigits: 2}).format(3)"),
        "3.00"
    );
    assert_eq!(
        s("new Intl.NumberFormat('en', {useGrouping: false}).format(12345)"),
        "12345"
    );
    assert_eq!(
        s("new Intl.NumberFormat('en', {style: 'percent'}).format(0.256)"),
        "26%"
    );
    assert_eq!(
        s("new Intl.NumberFormat('en-US', {style: 'currency', currency: 'USD'}).format(-1234.5)"),
        "-$1,234.50"
    );
    assert_eq!(
        s("new Intl.NumberFormat('en-US', {style: 'currency', currency: 'JPY'}).format(1234.5)"),
        "¥1,235"
    );
    assert_eq!(
        s("new Intl.NumberFormat('en', {maximumSignificantDigits: 3}).format(123456)"),
        "123,000"
    );
    assert_eq!(s("new Intl.NumberFormat('en').format(NaN)"), "NaN");
    assert_eq!(s("new Intl.NumberFormat('en').format(-Infinity)"), "-∞");
}

#[test]
fn number_format_compact_unit_and_parts() {
    assert_eq!(
        s("new Intl.NumberFormat('en', {notation: 'compact'}).format(1234)"),
        "1.2K"
    );
    assert_eq!(
        s("new Intl.NumberFormat('en', {notation: 'compact'}).format(12345678)"),
        "12M"
    );
    assert_eq!(
        s("new Intl.NumberFormat('en', {notation: 'compact'}).format(999999)"),
        "1M"
    );
    assert_eq!(
        s(
            "new Intl.NumberFormat('en', {notation: 'compact', compactDisplay: 'long'}).format(2500)"
        ),
        "2.5 thousand"
    );
    assert_eq!(
        s("new Intl.NumberFormat('en', {style: 'unit', unit: 'kilometer'}).format(5)"),
        "5 km"
    );
    assert_eq!(
        s(
            "new Intl.NumberFormat('en', {style: 'unit', unit: 'kilometer', unitDisplay: 'long'}).format(5)"
        ),
        "5 kilometers"
    );
    assert_eq!(
        s("JSON.stringify(new Intl.NumberFormat('en').formatToParts(-1234.5))"),
        r#"[{"type":"minusSign","value":"-"},{"type":"integer","value":"1"},{"type":"group","value":","},{"type":"integer","value":"234"},{"type":"decimal","value":"."},{"type":"fraction","value":"5"}]"#
    );
    assert_eq!(
        s("var f = new Intl.NumberFormat('en').format; f(1000)"),
        "1,000"
    );
    assert_eq!(
        s("new Intl.NumberFormat('fr-FR').resolvedOptions().locale"),
        "en-US"
    );
}

#[test]
fn locale_methods_route_through_intl() {
    assert_eq!(s("(1234.5).toLocaleString()"), "1,234.5");
    assert_eq!(
        s("(0.25).toLocaleString('en-US', {style: 'percent'})"),
        "25%"
    );
    assert_eq!(
        s("new Date(Date.UTC(2026, 11, 9, 15, 5, 9)).toLocaleDateString()"),
        "12/9/2026"
    );
    assert_eq!(
        s("new Date(Date.UTC(2026, 11, 9, 15, 5, 9)).toLocaleTimeString()"),
        "3:05:09 PM"
    );
    assert_eq!(
        s("new Date(Date.UTC(2026, 11, 9, 15, 5, 9)).toLocaleString()"),
        "12/9/2026, 3:05:09 PM"
    );
    assert_eq!(
        s(
            "new Date(Date.UTC(2026, 11, 9)).toLocaleDateString('en-US', {weekday: 'long', year: 'numeric', month: 'long', day: 'numeric'})"
        ),
        "Wednesday, December 9, 2026"
    );
}

#[test]
fn date_time_format_options_and_parts() {
    let d = "new Date(Date.UTC(2026, 0, 5, 0, 7, 3))";
    assert_eq!(
        s(&format!("new Intl.DateTimeFormat('en-US').format({d})")),
        "1/5/2026"
    );
    assert_eq!(
        s(&format!(
            "new Intl.DateTimeFormat('en-US', {{month: 'short', day: 'numeric'}}).format({d})"
        )),
        "Jan 5"
    );
    assert_eq!(
        s(&format!(
            "new Intl.DateTimeFormat('en-US', {{hour: 'numeric', minute: '2-digit', hour12: false}}).format({d})"
        )),
        "00:07"
    );
    assert_eq!(
        s(&format!(
            "new Intl.DateTimeFormat('en-US', {{dateStyle: 'medium', timeStyle: 'short'}}).format({d})"
        )),
        "Jan 5, 2026, 12:07 AM"
    );
    assert_eq!(
        s(&format!(
            "new Intl.DateTimeFormat('en-US', {{dateStyle: 'full', timeStyle: 'long', timeZone: 'UTC'}}).format({d})"
        )),
        "Monday, January 5, 2026 at 12:07:03 AM UTC"
    );
    assert_eq!(
        s(&format!(
            "new Intl.DateTimeFormat('en-US').formatToParts({d}).map(p => p.type).join()"
        )),
        "month,literal,day,literal,year"
    );
    assert_eq!(
        s("new Intl.DateTimeFormat().resolvedOptions().timeZone"),
        "UTC"
    );
    assert_eq!(
        s("new Intl.DateTimeFormat('en-US').resolvedOptions().locale"),
        "en-US"
    );
    assert_eq!(
        s("try { new Intl.DateTimeFormat().format(NaN); 'no' } catch (e) { e.name }"),
        "RangeError"
    );
}

#[test]
fn plural_rules_collator_and_lists() {
    assert_eq!(
        s("new Intl.PluralRules('en').select(1) + new Intl.PluralRules('en').select(2)"),
        "oneother"
    );
    let ordinal = "new Intl.PluralRules('en', {type: 'ordinal'})";
    assert_eq!(
        s(&format!(
            "[1,2,3,4,11,12,13,21,22,101].map(n => {ordinal}.select(n)).join()"
        )),
        "one,two,few,other,other,other,other,one,two,one"
    );
    assert_eq!(
        s("['b','A','a','B','c'].sort(new Intl.Collator().compare).join('')"),
        "aAbBc"
    );
    assert_eq!(
        s("['b','A','a','B','c'].sort((x, y) => x.localeCompare(y)).join('')"),
        "aAbBc"
    );
    assert_eq!(
        s("String(new Intl.Collator('en', {sensitivity: 'base'}).compare('a', 'Á'))"),
        "0"
    );
    assert_eq!(
        s("String(new Intl.Collator('en', {numeric: true}).compare('a10', 'a9'))"),
        "1"
    );
    assert_eq!(s("String('a'.localeCompare('b'))"), "-1");
    assert_eq!(
        s("new Intl.ListFormat('en').format(['a', 'b', 'c'])"),
        "a, b, and c"
    );
    assert_eq!(
        s("new Intl.ListFormat('en', {type: 'disjunction'}).format(['a', 'b'])"),
        "a or b"
    );
    assert_eq!(
        s("new Intl.ListFormat('en', {style: 'short'}).format(['a', 'b', 'c'])"),
        "a, b, & c"
    );
}

#[test]
fn relative_time_locale_and_statics() {
    assert_eq!(
        s("new Intl.RelativeTimeFormat('en').format(-3, 'day')"),
        "3 days ago"
    );
    assert_eq!(
        s("new Intl.RelativeTimeFormat('en').format(1, 'hours')"),
        "in 1 hour"
    );
    assert_eq!(
        s("new Intl.RelativeTimeFormat('en', {numeric: 'auto'}).format(-1, 'day')"),
        "yesterday"
    );
    assert_eq!(
        s("new Intl.RelativeTimeFormat('en', {numeric: 'auto'}).format(1, 'year')"),
        "next year"
    );
    let l = "new Intl.Locale('EN-latn-us')";
    assert_eq!(s(&format!("{l}.toString()")), "en-Latn-US");
    assert_eq!(
        s(&format!(
            "{l}.baseName + '|' + {l}.language + '|' + {l}.region"
        )),
        "en-Latn-US|en|US"
    );
    assert_eq!(
        s("Intl.getCanonicalLocales(['EN-us', 'en-US', 'de']).join()"),
        "en-US,de"
    );
    assert_eq!(
        s("Intl.NumberFormat.supportedLocalesOf(['en-GB', 'de', 'en']).join()"),
        "en-GB,en"
    );
    assert_eq!(
        s("try { Intl.getCanonicalLocales('!!'); 'no' } catch (e) { e.name }"),
        "RangeError"
    );
}
