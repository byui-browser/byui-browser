//! Interface objects for the CSSOM: `StyleSheet`, `CSSStyleSheet`,
//! `CSSRule` and its subclasses, `CSSStyleDeclaration`, `MediaList`, and
//! `StyleSheetList`.
//!
//! Rule and sheet objects from [`crate::style_sheets`] inherit from these
//! prototypes, so `rule instanceof CSSStyleRule` and
//! `sheet instanceof CSSStyleSheet` work. The members themselves stay own
//! properties of each object.
//!
//! Limitation: like the event interfaces, the prototypes are shared by every
//! realm in the process.

use js::{JsResult, Object, Realm, Value};

use crate::interfaces;

/// `(interface, parent)`, parents first.
const INTERFACES: &[(&str, Option<&str>)] = &[
    ("StyleSheet", None),
    ("CSSRule", None),
    ("CSSStyleRule", Some("CSSRule")),
    ("CSSImportRule", Some("CSSRule")),
    ("CSSGroupingRule", Some("CSSRule")),
    ("CSSConditionRule", Some("CSSGroupingRule")),
    ("CSSMediaRule", Some("CSSConditionRule")),
    ("CSSSupportsRule", Some("CSSConditionRule")),
    ("CSSFontFaceRule", Some("CSSRule")),
    ("CSSPageRule", Some("CSSGroupingRule")),
    ("CSSKeyframesRule", Some("CSSRule")),
    ("CSSKeyframeRule", Some("CSSRule")),
    ("CSSNamespaceRule", Some("CSSRule")),
    ("CSSStyleDeclaration", None),
    ("MediaList", None),
    ("StyleSheetList", None),
    ("CSSRuleList", None),
];

/// The rule interface for a `CSSRule.type` value.
fn rule_interface(rule_type: f64) -> &'static str {
    match rule_type as u32 {
        1 => "CSSStyleRule",
        3 => "CSSImportRule",
        4 => "CSSMediaRule",
        5 => "CSSFontFaceRule",
        6 => "CSSPageRule",
        7 => "CSSKeyframesRule",
        8 => "CSSKeyframeRule",
        10 => "CSSNamespaceRule",
        12 => "CSSSupportsRule",
        _ => "CSSRule",
    }
}

/// Links every prototype to its parent; idempotent.
fn link_prototypes() {
    for (name, parent) in INTERFACES {
        if let Some(parent) = parent {
            let prototype = interfaces::shared_prototype(name);
            if prototype.prototype().is_none() {
                prototype.set_prototype(Some(interfaces::shared_prototype(parent)));
            }
        }
    }
    let sheet = interfaces::shared_prototype("CSSStyleSheet");
    if sheet.prototype().is_none() {
        sheet.set_prototype(Some(interfaces::shared_prototype("StyleSheet")));
    }
}

/// Makes `rule` an instance of the interface for its `type`.
pub(crate) fn adopt_rule(rule: &Object, rule_type: f64) {
    link_prototypes();
    rule.set_prototype(Some(interfaces::shared_prototype(rule_interface(
        rule_type,
    ))));
}

/// Makes `sheet` a `CSSStyleSheet`.
pub(crate) fn adopt_sheet(sheet: &Object) {
    link_prototypes();
    sheet.set_prototype(Some(interfaces::shared_prototype("CSSStyleSheet")));
}

/// Registers the CSSOM interface objects (except the `CSSStyleSheet`
/// constructor, which [`crate::style_sheets`] registers; its prototype is
/// attached here).
pub(crate) fn register(realm: &mut Realm) -> JsResult<()> {
    link_prototypes();
    for (name, _) in INTERFACES {
        let (constructor, _) = interfaces::define(name, None, None);
        interfaces::attach(&constructor, &interfaces::shared_prototype(name));
        if *name == "CSSRule" {
            for (constant, value) in [
                ("STYLE_RULE", 1.0),
                ("CHARSET_RULE", 2.0),
                ("IMPORT_RULE", 3.0),
                ("MEDIA_RULE", 4.0),
                ("FONT_FACE_RULE", 5.0),
                ("PAGE_RULE", 6.0),
                ("KEYFRAMES_RULE", 7.0),
                ("KEYFRAME_RULE", 8.0),
                ("NAMESPACE_RULE", 10.0),
                ("SUPPORTS_RULE", 12.0),
            ] {
                constructor.set_read_only_property(constant, Value::Number(value));
            }
        }
        interfaces::expose(realm, name, Value::Function(constructor))?;
    }
    if let Some(Value::Function(sheet)) = realm.registered_global_value("CSSStyleSheet") {
        sheet.set_read_only_property(
            "prototype",
            Value::Object(interfaces::shared_prototype("CSSStyleSheet")),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use js::{Realm, Value};

    #[test]
    fn rules_and_sheets_inherit_from_cssom_interfaces() {
        let mut realm = Realm::new();
        crate::register_window_with_url(&mut realm, "https://example.test/").unwrap();
        let document = crate::Document::from_html_document(&html::parse_raw_html(
            "<style>p { color: red } @media print { p { color: blue } }</style>",
        ));
        crate::register_shared_document_with_location(
            &mut realm,
            Arc::new(Mutex::new(document)),
            js::Object::new(),
        )
        .unwrap();
        assert_eq!(
            realm.evaluate_script(
                "var sheet = document.styleSheets[0]; var rules = sheet.cssRules;\
                 [sheet instanceof CSSStyleSheet, sheet instanceof StyleSheet,\
                  rules[0] instanceof CSSStyleRule, rules[0] instanceof CSSRule,\
                  rules[1] instanceof CSSMediaRule, CSSRule.MEDIA_RULE,\
                  new CSSStyleSheet() instanceof CSSStyleSheet].join()"
            ),
            Ok(Value::String("true,true,true,true,true,4,true".into()))
        );
    }
}
