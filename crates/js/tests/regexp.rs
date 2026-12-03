//! Source-to-runtime coverage for regular expressions in both execution engines.
use js::{ExecutionMode, JsErrorCategory, Realm, Value, eval_with_mode, parse};

fn check(source: &str, expected: Value) {
    for mode in [ExecutionMode::Interpreter, ExecutionMode::Bytecode] {
        assert_eq!(
            eval_with_mode(source, mode)
                .unwrap_or_else(|error| panic!("{mode:?}: {source}: {error}")),
            expected,
            "{mode:?}: {source}"
        );
    }
}
fn boolean(source: &str) {
    check(source, Value::Boolean(true));
}
fn string(source: &str, expected: &str) {
    check(source, Value::String(expected.into()));
}

#[test]
fn literals_match_escapes_classes_and_flags() {
    boolean(r"/^ab+c$/i.test('ABBC') && !/^ab+c$/.test('xabbbc')");
    boolean(r"/\d+/.test('42') && !/\d/.test('٤') && !/\w/.test('é')");
    boolean(r"/[\dA-F]+/.test('A2') && /[\s\S]/.test('\n')");
    boolean(r"/\s/.test('\uFEFF') && !/\s/.test('\u0085')");
    boolean(r"/a(?=b)/.test('ab') && /(?<=a)b/.test('ab') && /(ab)\1/.test('abab')");
    boolean(r"/^b/m.test('a\rb') && !/a.b/.test('a\rb') && /a.b/s.test('a\nb')");
    boolean(r"! /a$/.test('a\n') && /a$/m.test('a\n')");
}

#[test]
fn parser_distinguishes_regex_from_division_using_expression_context() {
    boolean(r"var a = 24 / 3 / 2; a /= 2; a === 2 && /=/.test('=')");
    boolean(r#"var r = /[/'"`{}]/; r.test('/') && /a/.test('a')"#);
    boolean(r"var a = (function() { return 8; })() / 2; a === 4");
    boolean(r"var a = {n: 8}; (a.n) / 2 === 4 && ({n: 6}).n / 2 === 3");
    boolean(
        r"var a = false; if (true) a = /x/.test('x'); if (true) /x/.test('x'); {} /x/.test('x'); a",
    );
    boolean(r"function f() { return /x/; } f().test('x')");
}

#[test]
fn fresh_literals_and_constructor_clones_have_independent_state() {
    boolean(
        r"function f() { return /a/g; } var a = f(), b = f(); a.test('a'); a !== b && b.lastIndex === 0",
    );
    boolean(
        r"var a = /a/g; a.lastIndex = 2; var b = new RegExp(a); b !== a && b.lastIndex === 0 && b.flags === 'g' && RegExp(a) === a",
    );
    boolean(r"var a = RegExp('a', 'i'); a.test('A') && a instanceof RegExp");
    string(
        r"var r = /a/ymig; r.source + ':' + r.flags + ':' + r.global + ':' + r.sticky",
        "a:gimy:true:true",
    );
    string(r"String(new RegExp())", "/(?:)/");
    string(r"RegExp('/\n').toString()", r"/\/\n/");
}

#[test]
fn exec_exposes_captures_named_groups_and_utf16_indices() {
    boolean(
        r"var m = /(?<word>a)(b)?/d.exec('😀a'); m[0] === 'a' && m[1] === 'a' && m[2] === undefined && m.index === 2 && m.input === '😀a' && m.groups.word === 'a' && m.indices[0][0] === 2 && m.indices[0][1] === 3 && m.indices[2] === undefined && m.indices.groups.word[0] === 2",
    );
    boolean(r"/z/.exec('abc') === null && /a/.exec('a').groups === undefined");
}

#[test]
fn global_sticky_and_empty_exec_update_last_index() {
    boolean(
        r"var r = /a/g; r.lastIndex = 1; var ok = r.test('ba') && r.lastIndex === 2; ok && !r.test('ba') && r.lastIndex === 0",
    );
    boolean(
        r"var r = /a/y; r.lastIndex = 1; r.test('ba') && r.lastIndex === 2 && !r.test('a') && r.lastIndex === 0",
    );
    boolean(r"var r = /a/y; !r.test('ba') && r.lastIndex === 0");
    boolean(r"var r = /a/; r.lastIndex = 99; r.test('a') && r.lastIndex === 99");
    boolean(r"var r = /(?:)/g; r.exec('a'); r.lastIndex === 0");
    boolean(r"var r = /a/g; r.lastIndex = -5; r.test('a') && r.lastIndex === 1");
    boolean(r"var r = /a/g; r.lastIndex = Infinity; !r.test('a') && r.lastIndex === 0");
}

#[test]
fn string_match_and_search_support_patterns_and_preserve_state() {
    string(
        r"var r = /a/g; r.lastIndex = 50; var m = 'aba'.match(r); String(m) + ':' + r.lastIndex",
        "a,a:0",
    );
    boolean(r"'abc'.match(/z/g) === null && 'abc'.match(/(b)/)[1] === 'b'");
    boolean(r"'abc'.match('b')[0] === 'b' && 'abc'.search('b') === 1 && 'abc'.search(/z/) === -1");
    boolean(r"var r = /a/g; r.lastIndex = 99; 'ba'.search(r) === 1 && r.lastIndex === 99");
    check(r"'ab'.match(/(?:)/g).length", Value::Number(3.0));
}

#[test]
fn replace_handles_global_captures_substitutions_and_callbacks() {
    string(r"'a1b2'.replace(/\d/g, '#')", "a#b#");
    string(r"'a1b2'.replace(/\d/, '#')", "a#b2");
    string(
        r"'ab'.replace(/(a)(b)/, '$2$1:$$:$&:$01:$12:$99')",
        "ba:$:ab:a:a2:$99",
    );
    string(r"'abc'.replace(/b/, '$`-$\'')", "aa-cc");
    string(r"'ab'.replace(/(?<x>a)(z)?/, '$<x>:$2:$<missing>')", "a::b");
    string(
        r"'a1b2'.replace(/(\d)/g, function(all, digit, index, input) { return digit + index; })",
        "a11b23",
    );
    string(r"'ab'.replace(/(?:)/g, '-')", "-a-b-");
    boolean(r"var r = /a/g; 'aaa'.replace(r, 'b'); r.lastIndex === 0");
    // Adjacent string-only behavior must continue working.
    string(r"'aaa'.replace('a', 'b')", "baa");
}

#[test]
fn split_includes_captures_respects_limits_and_handles_empty_matches() {
    string(r"String('a1b2c'.split(/(\d)/))", "a,1,b,2,c");
    string(r"String('a1b2c'.split(/(\d)/, 3))", "a,1,b");
    string(r"String('abc'.split(/(?:)/))", "a,b,c");
    string(r"String('ab'.split(/(?=b)/))", "a,b");
    boolean(
        r"''.split(/(?:)/).length === 0 && ''.split(/a/).length === 1 && 'a'.split(/a/, 0).length === 0",
    );
    boolean(r"var r = /,/gy; r.lastIndex = 99; 'a,b'.split(r).length === 2 && r.lastIndex === 99");
    boolean(r"'a'.split(/(z)?/)[0] === 'a'");
}

#[test]
fn malformed_literals_are_syntax_errors_and_constructor_errors_are_catchable() {
    for source in [
        r"/[/",
        r"/(/",
        r"/a/gg",
        r"/a/z",
        "/a\n/",
        r"/unterminated",
        r"/a/\u0067",
    ] {
        let error = parse(source).expect_err(source);
        assert!(error.offset.is_some(), "{source}");
    }
    boolean(
        r"var ok = false; try { new RegExp('['); } catch (e) { ok = e instanceof SyntaxError; } ok",
    );
    boolean(
        r"var ok = false; try { RegExp('a', 'gg'); } catch (e) { ok = e.name === 'SyntaxError'; } ok",
    );
    boolean(
        r"var test = /a/.test, ok = false; try { test('a'); } catch (e) { ok = e.name === 'TypeError'; } ok",
    );
    for mode in [ExecutionMode::Interpreter, ExecutionMode::Bytecode] {
        assert_eq!(
            eval_with_mode("/a/zz", mode).unwrap_err().category,
            JsErrorCategory::Syntax
        );
    }
}

#[test]
fn regex_survives_across_realm_evaluations() {
    let realm = Realm::new();
    realm.evaluate_script("var pattern = /a/g;").unwrap();
    assert_eq!(
        realm.evaluate_script("pattern.test('aa')").unwrap(),
        Value::Boolean(true)
    );
    assert_eq!(
        realm.evaluate_script("pattern.lastIndex").unwrap(),
        Value::Number(1.0)
    );
    assert_eq!(
        realm.evaluate_script("pattern.test('aa')").unwrap(),
        Value::Boolean(true)
    );
    assert_eq!(
        realm.evaluate_script("pattern.lastIndex").unwrap(),
        Value::Number(2.0)
    );
}

#[test]
fn regex_inside_template_substitutions_keeps_delimiters_opaque() {
    string(
        r"`${ (function() { if (true) /}/.test('}'); {} /}/.test('}'); return true; })() }`",
        "true",
    );
    string(r"`${ (function() { return 8; })() / 2 }`", "4");
    string(r"`match:${ /[}']/g.test('}') }`", "match:true");
    string(
        r"`${ /a/.test('a') ? `${ /b/.test('b') }` : 'no' }`",
        "true",
    );
}

#[test]
fn supported_unicode_and_legacy_character_classes_have_explicit_semantics() {
    boolean(r"/😀/u.test('😀') && /^.$/u.test('😀')");
    boolean(r"!/[\w]/.test('é') && !/\bé\b/.test('é') && /\Bé\B/.test('é')");
    boolean(r"/[^]/.test('\n') && !/[]/.test('a') && /[a&&b]/.test('&')");
    boolean(
        r"/\u0061/.test('a') && /\cA/.test('\u0001') && /\v/.test('\u000b') && /\0/.test('\x00')",
    );
    boolean(r"/(?<x>a)\k<x>/.test('aa')");
    boolean(r"/\a/.test('a') && !/\a/.test('\x07') && /[\B]/.test('B')");
    string(
        r"'a.b[c]'.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')",
        r"a\.b\[c\]",
    );
    for source in [r"/(?i:a)/", r"/(?>a)/", r"/a++/", r"/a/uv"] {
        assert!(parse(source).is_err(), "{source}");
    }
}

#[test]
fn regex_errors_keep_source_locations_after_rescanning() {
    let source = "var a = /['`]/;\nvar b = /[}]/;\nlet c = ;";
    let error = parse(source).unwrap_err();
    assert_eq!(error.line, Some(3));
    assert_eq!(error.column, Some(9));
    assert_eq!(error.offset, source.rfind(';'));
}

#[test]
fn token_level_parser_accepts_explicit_regular_expression_tokens() {
    assert!(
        parse(r"`${ (function() { function f() {} /}/.test('}'); return true; })() }`").is_ok()
    );
    use js::lexer::Token;
    assert!(
        js::parser::parse(&[Token::RegExp {
            pattern: "a".into(),
            flags: "i".into()
        }])
        .is_ok()
    );
}

#[test]
fn expensive_backtracking_is_bounded() {
    let input = format!("{}!", "a".repeat(30));
    let source = format!(r"/^(a+)+\1$/.test('{input}')");
    for mode in [ExecutionMode::Interpreter, ExecutionMode::Bytecode] {
        let error = eval_with_mode(&source, mode).unwrap_err();
        assert_eq!(error.category, JsErrorCategory::Limit);
        assert_eq!(
            error.context.as_deref(),
            Some("regular expression matching")
        );
    }
}

#[test]
fn match_all_iterates_global_matches_without_moving_the_original() {
    string(
        r"var it = 'a1b22c333'.matchAll(/(\d+)/g); var a = it.next(), b = it.next(), c = it.next(), d = it.next(); a.value[1] + ',' + a.value.index + ',' + b.value[1] + ',' + c.value[0] + ',' + d.done + ',' + (d.value === undefined)",
        "1,1,22,333,true,true",
    );
    string(
        r"var m = [...'x1y2'.matchAll(/\d/g)]; m.length + ':' + m[0][0] + '@' + m[0].index + ',' + m[1][0] + '@' + m[1].index",
        "2:1@1,2@3",
    );
    string(
        r"var r = /a/g; r.lastIndex = 1; var x = [...'aaa'.matchAll(r)]; x.length + ',' + r.lastIndex",
        "2,1",
    );
    // A string argument becomes a global regex; empty matches advance.
    string(
        r"'ab'.matchAll('.').next().value[0] + ',' + [...'aXa'.matchAll('a')].length + ',' + [...'ab'.matchAll(/(?:)/g)].length",
        "a,2,3",
    );
    boolean(
        r"var ok = false; try { 'a'.matchAll(/a/); } catch (e) { ok = e.name === 'TypeError'; } ok",
    );
    // The bytecode engine's for...of consumes the iterator directly.
    assert_eq!(
        eval_with_mode(
            r"var n = 0; for (const m of 'aaa'.matchAll(/a/g)) { n += m.index; } n",
            ExecutionMode::Bytecode
        )
        .unwrap(),
        Value::Number(3.0)
    );
}

#[test]
fn replace_all_and_plain_string_replace_support_substitutions_and_callbacks() {
    string(r"'a.b.c'.replaceAll('.', '-')", "a-b-c");
    string(r"'aaa'.replaceAll(/a/g, '$&!')", "a!a!a!");
    string(r"'ab'.replaceAll('', '_')", "_a_b_");
    string(r"'ab'.replace('', '_')", "_ab");
    string(r"'abc'.replace('b', '$&$&$`$\'$$')", "abbac$c");
    string(
        r"'x-y-z'.replaceAll('-', function(m, i, s) { return '[' + m + i + s.length + ']'; })",
        "x[-15]y[-35]z",
    );
    string(
        r"'😀-😀-'.replaceAll('-', function(m, i) { return i; })",
        "😀2😀5",
    );
    boolean(
        r"var ok = false; try { 'a'.replaceAll(/a/, 'b'); } catch (e) { ok = e.name === 'TypeError'; } ok",
    );
}

#[test]
fn compile_recompiles_in_place() {
    string(
        r"var r = /a/g; r.lastIndex = 3; var same = r.compile('b+', 'i') === r; same + ',' + r.source + ',' + r.flags + ',' + r.global + ',' + r.lastIndex + ',' + r.test('BB')",
        "true,b+,i,false,0,true",
    );
    string(r"var r = /a/; r.compile(/x/gm); r.flags + r.source", "gmx");
    boolean(
        r"var ok = false; try { /a/.compile(/b/, 'g'); } catch (e) { ok = e.name === 'TypeError'; } ok",
    );
    boolean(
        r"var r = /a/, ok = false; try { r.compile('('); } catch (e) { ok = e.name === 'SyntaxError'; } ok && r.source === 'a'",
    );
}

#[test]
fn unicode_sets_flag_supports_nested_classes_difference_and_intersection() {
    boolean(r"/[\p{L}--[a-z]]/v.test('A') && !/[\p{L}--[a-z]]/v.test('a')");
    boolean(r"/[[a-z]&&[aeiou]]/v.test('e') && !/[[a-z]&&[aeiou]]/v.test('b')");
    boolean(r"/^[[a-c][x-z]]+$/v.test('azby') && /x/v.unicodeSets && !/x/u.unicodeSets");
    string(r"/x/vgi.flags", "giv");
    for source in [r"/a/uv", r"/[\q{abc}]/v", r"/[a~~b]/v", r"/a{/v", r"/\8/u"] {
        assert!(parse(source).is_err(), "{source}");
    }
}

#[test]
fn annex_b_legacy_escapes_match_browsers() {
    // Octal escapes, and \8 / \9 as plain digits.
    boolean(r"/\101/.test('A') && /\0101/.test('\x081') && /\8/.test('8') && /[\1]/.test('\x01')");
    // \N with too few groups is octal; \10 with one group is octal \10.
    boolean(r"/(a)\2/.test('a\x02') && /(a)\10/.test('a\x08') && /(a)\1/.test('aa')");
    // Braces and brackets that form no syntax are literals.
    boolean(r"/a{/.test('a{') && /a}/.test('a}') && /]/.test(']') && /a{1,2/.test('a{1,2')");
    boolean(r"/a{2}/.test('aa') && !/^a{2}$/.test('a')");
    // Identity escapes and incomplete escapes are the character itself.
    boolean(
        r"/\c/.test('\\c') && /\p/.test('p') && /\k/.test('k') && /\x4/.test('x4') && /\u12/.test('u12')",
    );
    // Escapes the backend reads as operators stay literal.
    boolean(r"/\</.test('<') && /\>/.test('>') && !/\</.test('a')");
    // Surrogate-pair escapes form one character.
    boolean(r"/^😀$/.test('😀') && /^\u{1F600}$/u.test('😀')");
}

#[test]
fn unmatched_and_forward_backreferences_match_empty() {
    boolean(r"/(a)|b\1/.test('b') && /^\1(a)$/.test('a') && /^(a\1)$/.test('a')");
    boolean(r"/(?<x>a)|b\k<x>/.test('b') && /^(?<x>a)\k<x>$/.test('aa')");
    string(r"String(/(a)?b\1/.exec('b'))", "b,");
}

#[test]
fn legacy_static_properties_track_the_last_match() {
    string(
        r"/(\w+)\s(\w+)/.test('hi hello world'); [RegExp.$1, RegExp.$2, RegExp.lastMatch, RegExp['$&'], RegExp.leftContext, RegExp.rightContext, RegExp.input, RegExp.lastParen, RegExp['$+'], RegExp.$3] + ''",
        "hi,hello,hi hello,hi hello,, world,hi hello world,hello,hello,",
    );
    string(
        r"'2024-01-05'.replace(/(\d+)-(\d+)-(\d+)/, function() { return RegExp.$3 + '/' + RegExp.$2; })",
        "05/01",
    );
}

#[test]
fn string_methods_dispatch_through_symbol_methods() {
    string(
        r"var o = {}; o[Symbol.replace] = function(s, r) { return 'R' + s + r; }; 'abc'.replace(o, 'Z')",
        "RabcZ",
    );
    string(
        r"var o = {}; o[Symbol.split] = function(s, l) { return 'S' + s + l; }; 'abc'.split(o, 2)",
        "Sabc2",
    );
    string(
        r"var o = {}; o[Symbol.match] = function(s) { return 'M' + s; }; 'q'.match(o)",
        "Mq",
    );
    string(
        r"var o = {}; o[Symbol.search] = function(s) { return 'F' + s; }; 'q'.search(o)",
        "Fq",
    );
    boolean(
        r"typeof RegExp.prototype[Symbol.matchAll] === 'function' && typeof RegExp.prototype[Symbol.split] === 'function'",
    );
    string(r"/b/[Symbol.replace]('abc', '-')", "a-c");
}

#[test]
fn script_defined_exec_is_used_by_regex_methods() {
    string(
        r"var r = /a/; r.exec = function(s) { return { 0: 'zz', index: 1, length: 1 }; }; r.test('x') + ',' + 'xyz'.replace(r, '#') + ',' + 'xyz'.search(r) + ',' + 'xyz'.match(r).index",
        "true,x#,1,1",
    );
    boolean(r"var r = /b/g; r.exec = function() { return null; }; 'abc'.match(r) === null");
    boolean(
        r"var r = /a/, ok = false; r.exec = function() { return 1; }; try { r.test('a'); } catch (e) { ok = e.name === 'TypeError'; } ok",
    );
}

#[test]
fn spread_accepts_iterator_objects() {
    string(
        r"var o = {}; o[Symbol.iterator] = function() { var i = 0; return { next: function() { i++; return { done: i > 3, value: i }; } }; }; String([...o])",
        "1,2,3",
    );
}
