use js::Realm;

#[test]
fn core_globals_are_available_in_fresh_realms_and_bytecode() {
    let source = "'' + Boolean(0) + ',' + Boolean('x') + ',' + Math.max(2, 7) + ',' + JSON.stringify([1, 'x']) + ',' + isNaN(NaN) + ',' + (Infinity > 1)";
    let realm = Realm::new();
    let interpreted = realm.evaluate_script(source).unwrap();
    let chunk = js::bytecode::compile(&js::parse(source).unwrap()).unwrap();
    let bytecode = js::Vm::new().execute(&chunk).unwrap();
    assert_eq!(interpreted, bytecode);
}

#[test]
fn json_parse_and_stringify_round_trip_nested_values() {
    let realm = Realm::new();
    let result = realm
        .evaluate_script(
            r#"var v = JSON.parse('{"a":[1,2,{"b":null}],"s":"x\\ny","t":true,"n":-1.5e2}');
            JSON.stringify(v) + '|' + v.a[2].b + '|' + v.n + '|' +
            JSON.stringify({x: undefined, f: function () {}, d: 1, toJSON: undefined}) + '|' +
            JSON.stringify([undefined, NaN]) + '|' +
            JSON.stringify({a: 1, b: [2]}, null, 2) + '|' +
            JSON.stringify({a: 1, b: 2}, ['b']) + '|' +
            JSON.parse('[1,2]', function (k, v) { return typeof v === 'number' ? v * 10 : v; })"#,
        )
        .unwrap();
    assert_eq!(
        result.to_string(),
        "{\"a\":[1,2,{\"b\":null}],\"s\":\"x\\ny\",\"t\":true,\"n\":-150}|null|-150|{\"d\":1}|[null,null]|{\n  \"a\": 1,\n  \"b\": [\n    2\n  ]\n}|{\"b\":2}|10,20"
    );
    let error = realm
        .evaluate_script("try { JSON.parse('{bad'); } catch (e) { e.name }")
        .unwrap();
    assert_eq!(error.to_string(), "SyntaxError");
    let cycle = realm
        .evaluate_script("var o = {}; o.o = o; try { JSON.stringify(o); } catch (e) { e.name }")
        .unwrap();
    assert_eq!(cycle.to_string(), "TypeError");
}

#[test]
fn math_members_are_available_to_page_scripts() {
    let realm = Realm::new();
    let result = realm.evaluate_script("[Math.atan2(1, 1), Math.hypot(3, 4), Math.acos(1), Math.acosh(1), Math.asinh(0), Math.atanh(0), Math.cbrt(27), Math.cosh(0), Math.fround(1.337), Math.imul(-1, 5), Math.log10(100), Math.expm1(0), Math.log1p(0), Math.sinh(0), Math.LOG10E, Math.LOG2E, Math.random() >= 0 && Math.random() < 1]").unwrap();
    assert_eq!(
        result.to_string(),
        "0.7853981633974483,5,0,0,0,0,3,1,1.3370000123977661,-5,2,0,0,0,0.4342944819032518,1.4426950408889634,true"
    );
}
