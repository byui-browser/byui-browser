//! The `Blob` constructor and its members.

use js::{Realm, Value};

fn realm() -> Realm {
    let mut realm = Realm::new();
    webapis::register_window(&mut realm).unwrap();
    realm
}

#[test]
fn blobs_measure_concatenate_and_slice_their_parts() {
    let realm = realm();
    assert_eq!(
        realm.evaluate_script(
            "var a = new Blob([')]}\\'\\n', '[\"w\\u00e9\"]'], {type: 'Application/JSON'});\
             var b = new Blob([a, new Uint8Array([33, 63])]);\
             var s = b.slice(-3, -1, 'text/plain');\
             [a.size, a.type, b.size, b.type === '', s.size, s.type, a instanceof Blob,\
              new Blob().size, new Blob(['x'], {type: 'b\\u00e9'}).type === ''].join()"
        ),
        Ok(Value::String(
            // 5 bytes of prefix + 7 bytes of JSON (é is 2 UTF-8 bytes).
            "12,application/json,14,true,2,text/plain,true,0,true".into()
        ))
    );
    assert!(realm.evaluate_script("new Blob('not a sequence')").is_err());
}

#[test]
fn blob_text_resolves_to_its_utf8_contents() {
    let realm = realm();
    realm
        .evaluate_script(
            "var out = ''; new Blob(['we', new Blob(['ath'])]).slice(0, 5).text()\
               .then(function (t) { out = t; });",
        )
        .unwrap();
    webapis::run_window_microtasks(
        &realm
            .registered_global_value("window")
            .and_then(|window| match window {
                Value::Object(window) => Some(window),
                _ => None,
            })
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        realm.evaluate_script("out"),
        Ok(Value::String("weath".into()))
    );
}
