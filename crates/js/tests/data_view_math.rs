use js::{Value, eval};

fn num(source: &str) -> f64 {
    match eval(source).unwrap() {
        Value::Number(n) => n,
        other => panic!("expected number for {source}, got {other:?}"),
    }
}

fn truthy(source: &str) -> bool {
    eval(source).unwrap() == Value::Boolean(true)
}

#[test]
fn math_clz32_and_other_functions() {
    assert_eq!(num("Math.clz32(1)"), 31.0);
    assert_eq!(num("Math.clz32(0)"), 32.0);
    assert_eq!(num("Math.clz32(-1)"), 0.0);
    assert_eq!(num("Math.clz32(4294967296)"), 32.0);
    assert_eq!(num("Math.tanh(0)"), 0.0);
    assert!((num("Math.tanh(1)") - 1f64.tanh()).abs() < 1e-12);
    assert_eq!(num("Math.log2(8)"), 3.0);
    assert_eq!(num("Math.asin(0)"), 0.0);
    assert_eq!(num("Math.atan(0)"), 0.0);
    assert_eq!(num("Math.round(-2.5)"), -2.0);
    assert_eq!(num("Math.round(2.5)"), 3.0);
    assert!(truthy("1 / Math.round(-0.2) === -Infinity"));
}

#[test]
fn data_view_reads_and_writes_with_endianness() {
    assert_eq!(
        num(
            "var b = new ArrayBuffer(16); var v = new DataView(b); v.setUint16(0, 0x1234); v.getUint8(0)"
        ),
        0x12 as f64
    );
    assert_eq!(
        num(
            "var v = new DataView(new ArrayBuffer(8)); v.setUint16(0, 0x1234, true); v.getUint8(0)"
        ),
        0x34 as f64
    );
    assert_eq!(
        num("var v = new DataView(new ArrayBuffer(8)); v.setInt32(0, -2); v.getInt32(0)"),
        -2.0
    );
    assert_eq!(
        num("var v = new DataView(new ArrayBuffer(8)); v.setInt32(0, -2); v.getUint32(0)"),
        4294967294.0
    );
    assert_eq!(
        num(
            "var v = new DataView(new ArrayBuffer(8)); v.setFloat64(0, 1.5, true); v.getFloat64(0, true)"
        ),
        1.5
    );
    assert_eq!(
        num("var v = new DataView(new ArrayBuffer(8)); v.setFloat32(0, 0.5); v.getFloat32(0)"),
        0.5
    );
    assert_eq!(
        num("var v = new DataView(new ArrayBuffer(8)); v.setInt8(0, 200); v.getInt8(0)"),
        -56.0
    );
    assert_eq!(
        num("var v = new DataView(new ArrayBuffer(8)); v.setBigInt64(0, -5); v.getBigInt64(0)"),
        -5.0
    );
}

#[test]
fn data_view_shares_storage_and_validates() {
    assert_eq!(
        num(
            "var b = new ArrayBuffer(8); var u = new Uint8Array(b); var v = new DataView(b, 2, 4); v.setUint8(1, 77); u[3]"
        ),
        77.0
    );
    assert_eq!(
        num(
            "var b = new ArrayBuffer(8); var v = new DataView(b, 2, 4); v.byteOffset * 10 + v.byteLength"
        ),
        24.0
    );
    assert!(truthy(
        "var b = new ArrayBuffer(8); new DataView(b).buffer === b"
    ));
    assert!(truthy(
        "var r = ''; try { new DataView(new ArrayBuffer(4), 5) } catch (e) { r = e instanceof RangeError } r"
    ));
    assert!(truthy(
        "var r = ''; try { new DataView(new ArrayBuffer(4), 2, 4) } catch (e) { r = e instanceof RangeError } r"
    ));
    assert!(truthy(
        "var r = ''; try { new DataView(new ArrayBuffer(4)).getUint32(1) } catch (e) { r = e instanceof RangeError } r"
    ));
    assert!(truthy(
        "var r = ''; try { new DataView({}) } catch (e) { r = e instanceof TypeError } r"
    ));
    assert!(truthy(
        "new DataView(new ArrayBuffer(1)) instanceof DataView"
    ));
}

#[test]
fn array_buffer_is_view_recognizes_data_views() {
    assert!(truthy(
        "ArrayBuffer.isView(new DataView(new ArrayBuffer(1)))"
    ));
    assert!(truthy("ArrayBuffer.isView(new Uint8Array(1))"));
    assert!(!truthy("ArrayBuffer.isView(new ArrayBuffer(1))"));
    assert!(!truthy("ArrayBuffer.isView({})"));
}
