//! Temporary: evaluate each file in bytecode mode and in a realm.
fn main() {
    for path in std::env::args().skip(1) {
        let src = std::fs::read_to_string(&path).unwrap();
        let result = js::eval_with_mode(&src, js::ExecutionMode::Bytecode);
        println!("eval:  {:?}", result.map(|v| v.to_string()));
        let realm = js::Realm::new();
        let result = realm.evaluate_script(&src);
        println!("realm: {:?}", result.map(|v| v.to_string()));
    }
}
