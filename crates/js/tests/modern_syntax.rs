//! ES2015-ES2022 syntax on the bytecode VM: parameters, destructuring,
//! classes, generators, async functions, and the lexical grammar.

use js::{ExecutionMode, Realm, Value, eval_with_mode};

/// Evaluates `source` on the bytecode VM, which must compile it.
fn run(source: &str) -> Value {
    eval_with_mode(source, ExecutionMode::Bytecode)
        .unwrap_or_else(|error| panic!("`{source}` failed: {error:?}"))
}

fn text(source: &str) -> String {
    run(source).to_string()
}

fn assert_text(cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        assert_eq!(text(source), *expected, "{source}");
    }
}

#[test]
fn default_parameters_see_earlier_parameters() {
    assert_text(&[
        ("function f(a, b = a + 1) { return a + b; } f(1)", "3"),
        ("function f(a, b = a + 1) { return a + b; } f(1, 5)", "6"),
        ("function f(a = 1) { return a; } f(null)", "null"),
        ("((a, b = 2) => a + b)(1)", "3"),
        (
            "var n = 0; function f(a = ++n) { return a; } f(); f(); f(9) + n",
            "11",
        ),
    ]);
}

#[test]
fn rest_parameters_collect_remaining_arguments() {
    assert_text(&[
        (
            "function f(a, ...rest) { return rest; } '' + f(1, 2, 3)",
            "2,3",
        ),
        ("((...all) => all.length)(1, 2, 3)", "3"),
        ("function f(...[a, b]) { return a + b; } f(1, 2)", "3"),
        ("function f(a, ...r) { return r.length; } f()", "0"),
    ]);
}

#[test]
fn destructuring_parameters_and_declarations() {
    assert_text(&[
        (
            "function f({a, b: [c] = [2]}) { return a + c; } f({a: 1})",
            "3",
        ),
        ("(([a, , b]) => a + b)([1, 2, 3])", "4"),
        (
            "let [a, , b = 3, ...c] = [1, 2]; '' + [a, b, c.length]",
            "1,3,0",
        ),
        (
            "const {x, y: {z = 4} = {}, ...rest} = {x: 1, w: 2}; x + z + rest.w",
            "7",
        ),
        ("let d, [, , f, m] = [1, 2, 3, 4]; f + m", "7"),
        ("var {['a' + 'b']: k} = {ab: 5}; k", "5"),
        ("let [p = 1, q = p + 1] = []; p + q", "3"),
        ("let [s, t] = 'hi'; s + t", "hi"),
        ("let [first] = new Set([7, 8]); first", "7"),
    ]);
}

#[test]
fn destructuring_assignment_targets_names_and_members() {
    assert_text(&[
        ("let a = 1, b = 2; [a, b] = [b, a]; '' + [a, b]", "2,1"),
        (
            "var o = {}; ({k: o.v, m: o['w'] = 3} = {k: 5}); o.v + o.w",
            "8",
        ),
        ("var x; ({x = 9} = {}); x", "9"),
        ("var x; var r = ([x] = [4]); r.length + x", "5"),
        ("var a, b; for ([a, b] of [[1, 2], [3, 4]]); a + b", "7"),
    ]);
}

#[test]
fn for_heads_and_catch_clauses_destructure() {
    assert_text(&[
        (
            "var s = 0; for (let [k, v] of Object.entries({a: 1, b: 2})) s += v; s",
            "3",
        ),
        (
            "var s = ''; for (const {n} of [{n: 'x'}, {n: 'y'}]) s += n; s",
            "xy",
        ),
        ("try { throw {code: 7}; } catch ({code}) { code }", "7"),
        ("for (var i in {a: 1}); i", "a"),
    ]);
}

#[test]
fn let_bindings_are_fresh_for_each_loop_iteration() {
    assert_text(&[
        (
            "var fns = []; for (let i = 0; i < 3; i++) fns.push(() => i); '' + fns.map(f => f())",
            "0,1,2",
        ),
        (
            "var fns = []; for (const x of [1, 2]) fns.push(() => x); '' + fns.map(f => f())",
            "1,2",
        ),
        (
            "var fns = []; for (let i = 0; i < 3; i++) { if (i == 1) continue; fns.push(() => i); } '' + fns.map(f => f())",
            "0,2",
        ),
    ]);
}

#[test]
fn functions_in_switch_cases_and_labels() {
    assert_text(&[
        ("switch (1) { case 1: function g() { return 4; } g() }", "4"),
        ("switch (1) { case 1: let a = 1; case 2: a += 1; }", "2"),
        (
            "try { switch (2) { case 1: let a = 1; case 2: a = 2; } } catch (e) { 'tdz' }",
            "tdz",
        ),
        (
            "var n = 0; outer: for (var i = 0; i < 3; i++) { for (var j = 0; j < 3; j++) { if (j == 1) continue outer; n++; } } n",
            "3",
        ),
        (
            "var n = 0; outer: for (const a of [1, 2]) { for (const b of [1, 2]) { if (b == 2) break outer; n++; } } n",
            "1",
        ),
    ]);
}

#[test]
fn spread_works_in_calls_arrays_and_objects() {
    assert_text(&[
        ("Math.max(...[1, 5], 3)", "5"),
        ("'' + [0, ...new Set([1, 2])]", "0,1,2"),
        (
            "JSON.stringify({...{a: 1}, b: 2, ...null})",
            "{\"a\":1,\"b\":2}",
        ),
        (
            "class A { constructor(...a) { this.n = a.length; } } new A(...[1, 2]).n",
            "2",
        ),
    ]);
}

#[test]
fn arrows_use_the_enclosing_this_and_arguments() {
    assert_text(&[
        ("function f() { return () => arguments[0]; } f(7)()", "7"),
        (
            "var o = { v: 3, m() { return [1].map(() => this.v)[0]; } }; o.m()",
            "3",
        ),
        (
            "function f() { return (() => () => arguments.length)()(); } f(1, 2)",
            "2",
        ),
    ]);
}

#[test]
fn tagged_templates_receive_cooked_and_raw_strings() {
    assert_text(&[
        (
            "function tag(s, ...v) { return s.join('|') + ':' + s.raw.join('|') + ':' + v; } tag`a${1}b\\n${2}`",
            "a|b\n|:a|b\\n|:1,2",
        ),
        ("var o = { t(s) { return this === o; } }; o.t`x`", "true"),
        ("String.raw`\\u0041${1}`", "\\u00411"),
    ]);
}

#[test]
fn classes_support_fields_private_names_and_static_blocks() {
    assert_text(&[
        (
            "class A { #x = 1; get x() { return this.#x; } inc() { this.#x++; return this; } } new A().inc().x",
            "2",
        ),
        (
            "class A { #m() { return 5; } call() { return this.#m(); } } new A().call()",
            "5",
        ),
        (
            "class A { #x; has(o) { return #x in o; } } new A().has(new A()) + ',' + new A().has({})",
            "true,false",
        ),
        (
            "class A { #x = 1; } Object.keys(new A()).length + JSON.stringify(new A())",
            "0{}",
        ),
        (
            "class A { static s = 5; static { this.t = this.s + 1; } } A.t",
            "6",
        ),
        ("class A { static v = this; } A.v === A", "true"),
        ("class A { v = 3; g = () => this.v; } new A().g()", "3"),
        (
            "class A { ['k' + 1]() { return 1; } 'quoted'() { return 2; } 3() { return 3; } } var a = new A(); a.k1() + a.quoted() + a[3]()",
            "6",
        ),
        (
            "class A { static async f() { return 1; } *g() { yield 2; } } typeof A.f() + new A().g().next().value",
            "object2",
        ),
    ]);
}

#[test]
fn derived_classes_initialize_fields_after_super() {
    assert_text(&[
        (
            "class A { a = 1; } class B extends A { b = this.a + 1; } new B().b",
            "2",
        ),
        (
            "class A { constructor(x) { this.x = x; } } class B extends A { y = 2; constructor(x) { if (x) super(x); else super(0); } } var b = new B(5); b.x + b.y",
            "7",
        ),
        (
            "class A { get v() { return 1; } } class B extends A { get v() { return super.v + 1; } } new B().v",
            "2",
        ),
        (
            "class A { m() { return 'a'; } } class B extends A { m() { return [1].map(() => super.m())[0]; } } new B().m()",
            "a",
        ),
        (
            "class A { static k() { return 'k'; } } class B extends A { ['m']() { return super['toString'] !== undefined; } } new B().m()",
            "true",
        ),
    ]);
}

#[test]
fn classes_can_extend_host_constructors() {
    assert_text(&[
        (
            "class E extends Error { constructor(m) { super(m); this.name = 'E'; } } var e = new E('boom'); e.message + (e instanceof E) + (e instanceof Error)",
            "boomtruetrue",
        ),
        ("class E extends Error {} new E('x').message", "x"),
    ]);
}

#[test]
fn class_methods_and_expressions_capture_enclosing_bindings() {
    assert_text(&[
        (
            "function f() { let x = 4; class A { m() { return x; } } return new A().m(); } f()",
            "4",
        ),
        (
            "const K = class Inner { make() { return new Inner(); } }; new K().make() instanceof K",
            "true",
        ),
        (
            "function f() { const n = 2; return class { static v = n * 2; }; } f().v",
            "4",
        ),
    ]);
}

#[test]
fn generators_yield_receive_and_delegate() {
    assert_text(&[
        ("function* g() { yield 1; yield 2; } '' + [...g()]", "1,2"),
        (
            "function* g() { const a = yield 1; return a * 2; } var it = g(); it.next(); JSON.stringify(it.next(4))",
            "{\"value\":8,\"done\":true}",
        ),
        (
            "function* g() { yield* [1, 2]; yield* inner(); } function* inner() { yield 3; } '' + [...g()]",
            "1,2,3",
        ),
        (
            "function* g() { try { yield 1; } catch (e) { yield 'caught ' + e; } } var it = g(); it.next(); it.throw('x').value",
            "caught x",
        ),
        (
            "function* g() { yield 1; yield 2; } var it = g(); it.next(); it.return(9).value + ',' + it.next().done",
            "9,true",
        ),
        (
            "var o = { *[Symbol.iterator]() { yield 'a'; } }; '' + [...o]",
            "a",
        ),
        (
            "function* g() { for (const x of [1, 2, 3]) yield x * 2; } var s = 0; for (const v of g()) s += v; s",
            "12",
        ),
        (
            "function* g() { let i = 0; while (true) yield i++; } var [a, b, c] = g(); a + b + c",
            "3",
        ),
    ]);
}

/// Runs `setup` in a realm (whose promise jobs run after each script),
/// then returns the value of `result` from a second script.
fn after_jobs(setup: &str, result: &str) -> String {
    let realm = Realm::new();
    realm
        .evaluate_script(setup)
        .unwrap_or_else(|error| panic!("`{setup}` failed: {error:?}"));
    realm.evaluate_script(result).unwrap().to_string()
}

#[test]
fn async_functions_await_promises_in_order() {
    assert_eq!(
        after_jobs(
            "var log = []; async function f(v) { log.push('start'); const w = await v; log.push(w); return w * 2; }
             f(Promise.resolve(3)).then(v => log.push(v)); log.push('sync');",
            "log.join()",
        ),
        "start,sync,3,6"
    );
    assert_eq!(
        after_jobs(
            "var out; const g = async () => { try { await Promise.reject(new Error('x')); } catch (e) { return 'caught ' + e.message; } };
             g().then(v => out = v);",
            "out",
        ),
        "caught x"
    );
    assert_eq!(
        after_jobs(
            "var out; async function f() { throw new Error('bad'); } f().catch(e => out = e.message);",
            "out",
        ),
        "bad"
    );
    assert_eq!(
        after_jobs(
            "var out = []; class C { async m(x) { await null; return this.k + x; } k = 1; } new C().m(2).then(v => out.push(v));
             (async function () { for (const p of [1, 2]) out.push(await p); })();",
            "out.join()",
        ),
        "1,3,2"
    );
}

#[test]
fn optional_chaining_nullish_and_logical_assignment() {
    assert_text(&[
        ("var a = null; a?.b.c ?? 'n'", "n"),
        (
            "var o = { f() { return 1; } }; o.f?.() + (o.g?.() ?? 1)",
            "2",
        ),
        ("var o = { k: [5] }; o?.['k']?.[0]", "5"),
        ("var v = null; v ??= 4; v ||= 5; v &&= v + 1; v", "5"),
        ("2 ** 10", "1024"),
        ("new.target === undefined", "true"),
        (
            "function C() { this.t = new.target === C; } new C().t",
            "true",
        ),
    ]);
}

#[test]
fn numeric_literals_accept_separators_radix_prefixes_and_bigint_suffixes() {
    assert_text(&[
        ("1_000_000", "1000000"),
        ("0b101 + 0o17 + 0xF_F", "275"),
        ("10n + 1", "11"),
        ("0.5_5", "0.55"),
        ("'\\101\\x41'", "AA"),
    ]);
    for bad in ["1__0", "1_", "0b2", "0o8", "1._5"] {
        assert!(js::parse(bad).is_err(), "{bad}");
    }
}

#[test]
fn regular_expression_literals_accept_modern_flags() {
    assert_text(&[
        ("/a.b/s.test('a\\nb')", "true"),
        ("/\\u{61}/u.test('a')", "true"),
        ("var r = /a/y; r.test('ba')", "false"),
    ]);
}

#[test]
fn object_literal_methods_and_accessors() {
    assert_text(&[
        (
            "var o = { async f() { return 1; }, *g() { yield 2; }, get h() { return 3; } }; typeof o.f() + o.g().next().value + o.h",
            "object23",
        ),
        (
            "var async = 1, get = 2; ({ async, get }).async + ({ async, get }).get",
            "3",
        ),
        (
            "var o = { async: 1, get: 2, set() { return 3; } }; o.async + o.get + o.set()",
            "6",
        ),
    ]);
}

#[test]
fn async_generators_are_reported_as_unsupported() {
    let program = js::parse("async function* g() {}").unwrap();
    let error = js::bytecode::compile(&program).unwrap_err();
    assert!(error.is_unsupported(), "{error}");
}

#[test]
fn callbacks_of_built_ins_see_top_level_bindings() {
    assert_text(&[
        (
            "var top = 5; '' + [1, 2].map(function (x) { return x + top; })",
            "6,7",
        ),
        (
            "let total = 0; [1, 2].forEach(x => { total += x; }); total",
            "3",
        ),
        (
            "function f() { var s = 0; for (var i = 0; i < arguments.length; i++) s += arguments[i]; return s; } f(1, 2, 3)",
            "6",
        ),
    ]);
}

#[test]
fn continue_in_for_of_starts_a_fresh_constant_binding() {
    assert_text(&[
        (
            "var s = 0; for (const a of [1, 2, 3]) { if (a == 2) continue; s += a; } s",
            "4",
        ),
        (
            "var s = 0; loop: for (const a of [1, 2, 3]) { switch (a) { case 2: continue loop; case 3: break loop; } s += a; } s",
            "1",
        ),
        (
            "var s = ''; for (const k in {a: 1, b: 2}) { if (k == 'a') continue; s += k; } s",
            "b",
        ),
    ]);
}

#[test]
fn more_destructuring_and_class_forms() {
    assert_text(&[
        (
            "function f({a = 1, b} = {}, [c] = [3]) { return a + (b || 0) + c; } f() + f({b: 2}, [5])",
            "12",
        ),
        (
            "var arr = []; for (var [i, j] = [0, 10]; i < 3; i++) arr.push(i + j); '' + arr",
            "10,11,12",
        ),
        (
            "class P { static #count = 0; static inc() { return ++P.#count; } } P.inc(); P.inc()",
            "2",
        ),
        ("blk: { var n = 1; break blk; n = 2; } n", "1"),
        (
            "function* t() { try { yield 1; } finally { yield 2; } } '' + [...t()]",
            "1,2",
        ),
        ("var { [`k${1}`]: v } = { k1: 9 }; v", "9"),
        ("try { null.x; } catch { 'caught' }", "caught"),
    ]);
}

#[test]
fn regular_expressions_and_division_are_told_apart() {
    assert_text(&[
        ("var a = 8; a / 2 / 2", "2"),
        ("(6) / 3", "2"),
        ("var x = 2; x++ / 2", "1"),
        ("var g = 2, i = 1; 4 /g/ i", "2"),
        ("var y = 9\n/3/1; y", "3"),
        ("var t; if (1) /b/.test('b') ? t = 1 : t = 2; t", "1"),
        ("'' + [/a/.source, 1 / 2, `${/c/g.flags}`]", "a,0.5,g"),
        ("var o = {}; o.n = 6; o.n /= 2; o.n", "3"),
        ("var s = ['x/y', 'z'].join('/'); s.split(/\\//).length", "3"),
        ("var f = function () {} / 1; typeof f", "number"),
    ]);
}
