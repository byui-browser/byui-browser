use js::bytecode::{Instruction, compile};
use js::{Value, Vm, parse};

#[test]
fn execution_modes_select_vm_for_programs_with_compiled_functions() {
    assert_eq!(
        js::eval_with_mode("let n = 2; n * 3", js::ExecutionMode::Bytecode).unwrap(),
        Value::Number(6.0)
    );
    assert_eq!(
        js::eval_with_mode(
            "function f() { return 4; } f()",
            js::ExecutionMode::Automatic
        )
        .unwrap(),
        Value::Number(4.0)
    );
    let error = js::eval_with_mode("missing", js::ExecutionMode::Automatic).unwrap_err();
    assert_eq!(error.category, js::JsErrorCategory::Runtime);
    assert_eq!(error.message, "`missing` is not defined");

    let source = "if (true) function conditional() { return 1; } 8";
    assert_eq!(
        js::eval_with_mode(source, js::ExecutionMode::Automatic),
        js::eval_with_mode(source, js::ExecutionMode::Interpreter)
    );
}

#[test]
fn ordinary_functions_receive_an_arguments_object_with_length_and_indexes() {
    assert_eq!(
        js::eval_with_mode(
            "function f() { return arguments.length; } f(1, 2)",
            js::ExecutionMode::Bytecode
        ),
        Ok(Value::Number(2.0))
    );
    assert_eq!(
        js::eval_with_mode(
            "function f() { return arguments[1]; } f(1, 7)",
            js::ExecutionMode::Bytecode
        ),
        Ok(Value::Number(7.0))
    );
    assert_eq!(
        js::eval_with_mode(
            "function f(arguments) { return arguments; } f(9)",
            js::ExecutionMode::Bytecode
        ),
        Ok(Value::Number(9.0)),
        "a parameter named arguments shadows the implicit binding"
    );
}

#[test]
fn eval_keeps_long_compilable_scripts_on_the_bytecode_path() {
    // Previously `eval` forced the tree-walk interpreter for any source longer
    // than 256 bytes. A realistic page script is far larger than that.
    let mut source = String::from("let total = 0;\n");
    for index in 0..80 {
        source.push_str(&format!("total = total + {};\n", index + 1));
    }
    source.push_str("total");
    assert!(
        source.len() > 256,
        "fixture must exceed the retired size gate (got {} bytes)",
        source.len()
    );

    let expected = Value::Number((1..=80).sum::<i32>() as f64);
    assert_eq!(
        js::eval_with_mode(&source, js::ExecutionMode::Bytecode).unwrap(),
        expected,
        "long script must compile and run on the VM"
    );
    assert_eq!(
        js::eval(&source).unwrap(),
        expected,
        "eval must use Automatic/bytecode for long compilable scripts"
    );
    assert_eq!(
        js::eval_with_limits(&source, js::runtime::ExecutionLimits::default()).unwrap(),
        expected
    );
}

#[test]
fn long_compilable_scripts_use_bytecode_through_eval() {
    // Classes only run on the VM. Before this change, `eval` forced the
    // tree-walk interpreter for any source longer than 256 bytes, so a padded
    // class script failed. Keeping it on Automatic proves the length gate is gone.
    let source = format!(
        "{}; class A {{ value() {{ return 7; }} }} new A().value()",
        "0;".repeat(200)
    );
    assert!(
        source.len() > 256,
        "fixture must exceed the old length gate"
    );
    assert_eq!(js::eval(&source), Ok(Value::Number(7.0)));
    assert_eq!(
        js::eval_with_mode(&source, js::ExecutionMode::Bytecode),
        Ok(Value::Number(7.0))
    );
}

#[test]
fn long_scripts_stay_on_bytecode_with_custom_limits() {
    let source = format!(
        "{}; class A {{ value() {{ return 3; }} }} new A().value()",
        "1;".repeat(200)
    );
    assert!(source.len() > 256);
    let limits = js::runtime::ExecutionLimits::default();
    assert_eq!(
        js::eval_with_limits(&source, limits),
        Ok(Value::Number(3.0))
    );
}

#[test]
fn vm_runtime_errors_are_not_retried_in_the_interpreter() {
    let error = js::eval_with_mode("const n = 1; n = 2", js::ExecutionMode::Automatic)
        .expect_err("VM const assignment must fail");
    assert_eq!(error.category, js::JsErrorCategory::Runtime);
    assert_eq!(error.message, "Assignment to constant `n`");
}

#[test]
fn function_frames_match_the_evaluator_for_recursion_and_completion() {
    for source in [
        "function factorial(n) { if (n <= 1) return 1; return n * factorial(n - 1); } factorial(6)",
        "function identity(value) { return value; } identity()",
        "function noReturn() { let value = 1; } noReturn()",
        "function early() { return; 9; } early()",
        "let order = 0; function pair(a, b) { return a * 10 + b; } pair(order = order + 1, order = order + 1) + order",
    ] {
        let program = parse(source).expect("source should parse");
        let chunk = compile(&program).expect("function source should compile");
        assert_eq!(
            Vm::new().execute(&chunk),
            js::eval(source),
            "VM differs from evaluator for {source}"
        );
    }
}

#[test]
fn automatic_mode_falls_back_for_functions_with_enclosing_bindings() {
    let source = "function makeCounter() { let count = 0; function next() { count = count + 1; return count; } return next; } let counter = makeCounter(); counter() + counter()";
    assert_eq!(
        js::eval_with_mode(source, js::ExecutionMode::Automatic),
        Ok(Value::Number(3.0))
    );
}

#[test]
fn automatic_mode_falls_back_for_block_functions() {
    let source =
        "let read; { let value = 12; function capture() { return value; } read = capture; } read()";
    assert_eq!(
        js::eval_with_mode(source, js::ExecutionMode::Automatic),
        Ok(Value::Number(12.0))
    );
}

#[test]
fn call_depth_and_non_function_calls_are_structured_runtime_errors() {
    let source = "function recurse() { return recurse(); } recurse()";
    let program = parse(source).expect("source should parse");
    let chunk = compile(&program).expect("recursive call should compile");
    let limits = js::runtime::ExecutionLimits {
        call_depth_limit: 2,
        ..js::runtime::ExecutionLimits::default()
    };
    let error = Vm::new()
        .execute_with_limits(&chunk, limits)
        .expect_err("recursion should hit call depth limit");
    assert_eq!(error.category, js::JsErrorCategory::Limit);
    assert_eq!(error.message, "Maximum call stack size exceeded");
    assert_eq!(error.context.as_deref(), Some("bytecode call depth"));
    assert_eq!(
        js::runtime::evaluate_program_with_limits(&program, limits)
            .unwrap_err()
            .message,
        error.message
    );

    let error = js::eval_with_mode("1()", js::ExecutionMode::Bytecode)
        .expect_err("a number is not callable");
    assert_eq!(error.category, js::JsErrorCategory::Runtime);
    assert_eq!(error.context.as_deref(), Some("function call"));
    assert_eq!(
        js::eval("1()").unwrap_err().category,
        js::JsErrorCategory::Runtime
    );
}

fn execute(source: &str) -> Value {
    let program = parse(source).expect("source should parse");
    let chunk = compile(&program).expect("source should compile");
    Vm::new().execute(&chunk).expect("bytecode should execute")
}

#[test]
fn compiles_and_executes_expression_subset() {
    assert_eq!(execute("1 + 2 * 3"), Value::Number(7.0));
    assert_eq!(execute("-'4'"), Value::Number(-4.0));
    assert_eq!(
        execute("false || 'fallback'"),
        Value::String("fallback".into())
    );
    assert_eq!(execute("1; { 2 }"), Value::Number(2.0));
}

#[test]
fn logical_operations_short_circuit() {
    assert_eq!(execute("true || (1 / 0)"), Value::Boolean(true));
    assert_eq!(execute("false && (1 / 0)"), Value::Boolean(false));
}

#[test]
fn bindings_compile_and_execute() {
    assert_eq!(
        execute("var value = 1; value = value + 2; value"),
        Value::Number(3.0)
    );
    assert_eq!(
        execute("let value = 1; { let value = 2; value = 3; } value"),
        Value::Number(1.0)
    );
    assert_eq!(execute("const value = 4; value"), Value::Number(4.0));
}

#[test]
fn array_literals_compile_and_preserve_order_and_identity() {
    assert_eq!(execute("[1, 2, 3][1]"), Value::Number(2.0));
    assert_eq!(execute("[1, , 3].length"), Value::Number(3.0));
    assert_eq!(execute("let a = [1]; a[0] = 4; a[0]"), Value::Number(4.0));
    assert_eq!(execute("let a = []; a === a"), Value::Boolean(true));
    assert_eq!(
        execute("let i = 0; [i = i + 1, i = i + 1]; i"),
        Value::Number(2.0)
    );
}

#[test]
fn arrows_compile_expression_and_block_bodies_and_cannot_be_constructed() {
    assert_eq!(
        execute("const add = (a, b) => a + b; add(2, 3)"),
        Value::Number(5.0)
    );
    assert_eq!(
        execute("const choose = value => { if (value) return 'yes'; return 'no'; }; choose(true)"),
        Value::String("yes".into())
    );

    let program = parse("const f = () => 1; new f()").unwrap();
    let chunk = compile(&program).expect("arrow should compile");
    assert!(Vm::new().execute(&chunk).is_err());
}

#[test]
fn arrows_capture_locals_and_nested_arrows_share_their_cells() {
    assert_eq!(
        execute("const make = base => () => base; const read = make(7); read()"),
        Value::Number(7.0)
    );
    assert_eq!(
        execute(
            "const make = () => { let count = 0; return () => { count = count + 1; return count; }; }; const next = make(); next() + next()"
        ),
        Value::Number(3.0)
    );
}

#[test]
fn arrows_support_recursion_and_missing_arguments() {
    assert_eq!(
        execute(
            "let factorial = n => { if (n < 2) return 1; return n * factorial(n - 1); }; factorial(5)"
        ),
        Value::Number(120.0)
    );
    assert_eq!(execute("((left, right) => right)(4)"), Value::Undefined);
}

#[test]
fn arrows_capture_lexical_this() {
    assert_eq!(
        execute(
            "class Counter { constructor() { this.value = 9; this.read = () => this.value; } } new Counter().read()"
        ),
        Value::Number(9.0)
    );
}

#[test]
fn additional_statement_forms_run_in_bytecode() {
    assert_eq!(
        execute("let i = 0; do { i = i + 1; } while (i < 3); i"),
        Value::Number(3.0)
    );
    assert_eq!(
        execute("let total = 0; for (const value of [1, 2, 3]) { total = total + value; } total"),
        Value::Number(6.0)
    );
    assert_eq!(
        execute(
            "let total = ''; for (const key in ({ a: 1, b: 2 })) { total = total + key; } total"
        ),
        Value::String("ab".into())
    );
    assert_eq!(
        execute("switch (2) { case 1: 10; break; case 2: 20; break; default: 30; }"),
        Value::Number(20.0)
    );
    assert_eq!(
        execute("let n = 0; outer: while (n < 3) { n = n + 1; continue outer; } n"),
        Value::Number(3.0)
    );
    assert_eq!(
        execute(
            "let n = 0; for (const a of [1, 2]) { for (const b of [3]) { break; } n = n + 1; } n"
        ),
        Value::Number(2.0)
    );
}

#[test]
fn binding_errors_are_reported() {
    let program = parse("{ value; let value = 1; }").expect("source should parse");
    let chunk = compile(&program).expect("source should compile");
    let error = Vm::new().execute(&chunk).expect_err("TDZ read should fail");
    assert_eq!(error.message, "Cannot access `value` before initialization");

    let program = parse("const value = 1; value = 2;").expect("source should parse");
    let chunk = compile(&program).expect("source should compile");
    let error = Vm::new()
        .execute(&chunk)
        .expect_err("const write should fail");
    assert_eq!(error.message, "Assignment to constant `value`");

    let program = parse("missing").expect("source should parse");
    let chunk = compile(&program).expect("unresolved names compile for VM diagnostics");
    let error = Vm::new()
        .execute(&chunk)
        .expect_err("unknown read should fail");
    assert_eq!(error.message, "`missing` is not defined");
}

#[test]
fn each_execution_starts_with_fresh_bindings() {
    let program = parse("var value = 1; value").expect("source should parse");
    let chunk = compile(&program).expect("source should compile");
    let mut vm = Vm::new();
    assert_eq!(vm.execute(&chunk).unwrap(), Value::Number(1.0));
    assert_eq!(vm.execute(&chunk).unwrap(), Value::Number(1.0));
}

#[test]
fn chunk_keeps_constants_separate_from_instructions() {
    let program = parse("'hello'").expect("source should parse");
    let chunk = compile(&program).expect("source should compile");
    assert!(
        chunk
            .code
            .iter()
            .any(|instruction| matches!(instruction, Instruction::Constant(0)))
    );
    assert_eq!(chunk.constants, vec![Value::String("hello".into())]);
}

#[test]
fn control_flow_preserves_truthiness_and_completion_values() {
    assert_eq!(execute("if ('yes') { 1 } else { 2 }"), Value::Number(1.0));
    assert_eq!(execute("if (0) 1; else 2"), Value::Number(2.0));
    assert_eq!(execute("if (false) 1"), Value::Undefined);
    assert_eq!(execute("while (false) 1"), Value::Undefined);
    assert_eq!(
        execute("let i = 0; while (i < 3) { i = i + 1; } i"),
        Value::Number(3.0)
    );
    assert_eq!(
        execute("if (true) { if (false) 1; else 2 } else 3"),
        Value::Number(2.0)
    );
}

#[test]
fn control_flow_keeps_short_circuit_evaluation_order() {
    assert_eq!(
        execute("let i = 0; false && (i = 1); true || (i = 2); i"),
        Value::Number(0.0)
    );
    assert_eq!(
        execute("let i = 0; while (i < 2) { i = i + 1; if (i == 1) 10; else 20 }"),
        Value::Number(20.0)
    );
}

#[test]
fn for_loops_compile_all_clauses_and_abrupt_exits() {
    assert_eq!(
        execute("let total = 0; for (let i = 0; i < 4; i = i + 1) total = total + i; total"),
        Value::Number(6.0)
    );
    assert_eq!(
        execute("let i = 0; for (;;) { i = i + 1; if (i == 3) break; } i"),
        Value::Number(3.0)
    );
    assert_eq!(
        execute(
            "let total = 0; for (let i = 0; i < 4; i = i + 1) { if (i == 1) continue; total = total + i; } total"
        ),
        Value::Number(5.0)
    );
    assert_eq!(
        execute(
            "let total = 0; for (let i = 0; i < 3; i = i + 1) { for (let j = 0; j < 3; j = j + 1) { if (j == 1) break; total = total + 1; } } total"
        ),
        Value::Number(3.0)
    );
}

#[test]
fn vm_limits_bound_bytecode_execution() {
    let program = parse("while (true) { }").expect("source should parse");
    let chunk = compile(&program).expect("source should compile");
    let limits = js::runtime::ExecutionLimits {
        step_limit: 10_000,
        call_depth_limit: 0,
        loop_iteration_limit: 3,
    };
    let error = Vm::new()
        .execute_with_limits(&chunk, limits)
        .expect_err("infinite loop should hit its loop limit");
    assert_eq!(error.category, js::JsErrorCategory::Limit);
    assert_eq!(error.message, "Script exceeded the loop iteration limit");

    let limits = js::runtime::ExecutionLimits {
        step_limit: 2,
        ..js::runtime::ExecutionLimits::default()
    };
    let error = Vm::new()
        .execute_with_limits(&chunk, limits)
        .expect_err("infinite loop should hit its step limit");
    assert_eq!(error.message, "Script exceeded the evaluation step limit");
}

#[test]
fn disassembly_is_stable_and_includes_constants_jumps_and_locations() {
    let mut chunk = js::bytecode::Chunk::new();
    let constant = chunk.add_constant(Value::String("hello".into())).unwrap();
    chunk.emit_at(
        Instruction::Constant(constant),
        Some(js::bytecode::SourceLocation {
            offset: 0,
            line: 1,
            column: 1,
        }),
    );
    let jump = chunk.emit(Instruction::JumpIfFalse(usize::MAX));
    chunk.emit(Instruction::Return);
    chunk.code[jump] = Instruction::JumpIfFalse(2);

    assert_eq!(
        chunk.disassemble(),
        "== script ==\n0000 1:1 CONSTANT 0 (String(\"hello\"))\n0001 JUMP_IF_FALSE -> 0002\n0002 Return\n"
    );
}

#[test]
fn invalid_jump_reports_its_instruction_location() {
    let mut chunk = js::bytecode::Chunk::new();
    chunk.emit_at(
        Instruction::JumpIfTrue(99),
        Some(js::bytecode::SourceLocation {
            offset: 4,
            line: 2,
            column: 3,
        }),
    );
    let error = Vm::new().execute(&chunk).unwrap_err();
    assert_eq!(error.message, "bytecode jump target is invalid");
    assert_eq!(error.location.unwrap().line, 2);
}
