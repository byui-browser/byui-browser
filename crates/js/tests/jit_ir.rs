//! Tests for the baseline JIT IR and bytecode-to-IR lowering (issue #492).

use js::ast::{BinaryOperator, UnaryOperator, VarKind};
use js::bytecode::{Chunk, Instruction, compile};
use js::jit::{
    BlockId, Constant, Edge, IrBuilder, IrFunction, IrLocal, IrOp, LocalId, LowerError,
    MalformedReason, Terminator, ValueId, VerifyError, lower_chunk, lower_function,
};
use js::{Value, Vm, parse};

/// Compiles `source` and lowers the first function it declares.
fn lower_first_function(source: &str) -> Result<IrFunction, LowerError> {
    let chunk = compile(&parse(source).expect("source parses")).expect("source compiles");
    lower_function(&chunk.functions[0])
}

fn ops(function: &IrFunction) -> Vec<&IrOp> {
    function
        .blocks
        .iter()
        .flat_map(|block| block.insts.iter().map(|inst| &inst.op))
        .collect()
}

fn hand_chunk(code: Vec<Instruction>, constants: Vec<Value>) -> Chunk {
    let mut chunk = Chunk::new();
    chunk.constants = constants;
    chunk.names = vec!["x".to_owned()];
    for instruction in code {
        chunk.emit(instruction);
    }
    chunk
}

// ---------------------------------------------------------------- IR itself

fn const_inst(builder: &mut IrBuilder, block: BlockId, n: f64) -> ValueId {
    builder
        .push(block, IrOp::Constant(Constant::Number(n)), 0)
        .unwrap()
}

#[test]
fn builder_creates_a_verified_function() {
    let mut builder = IrBuilder::new("f", 0);
    let entry = builder.new_block(0, 0);
    let one = const_inst(&mut builder, entry, 1.0);
    let two = const_inst(&mut builder, entry, 2.0);
    let sum = builder
        .push(
            entry,
            IrOp::Binary {
                op: BinaryOperator::Add,
                lhs: one,
                rhs: two,
            },
            2,
        )
        .unwrap();
    builder.terminate(entry, Terminator::Return(sum));
    let function = builder.finish().expect("valid function");
    assert_eq!(function.value_count, 3);
    assert_eq!(function.entry, BlockId(0));
    assert_eq!(
        function.to_string(),
        "fn \"f\" (params 0)\nb0():  ; bytecode 0\n  v0 = const Number(1.0)\n  v1 = const Number(2.0)\n  v2 = Add v0, v1\n  return v2\n"
    );
}

#[test]
fn builder_rejects_unterminated_blocks() {
    let mut builder = IrBuilder::new("f", 0);
    builder.new_block(0, 0);
    assert_eq!(builder.finish(), Err(VerifyError::UnknownBlock(BlockId(0))));
}

fn valid_function() -> IrFunction {
    let mut builder = IrBuilder::new("f", 1);
    let entry = builder.new_block(0, 0);
    let arg = builder.push(entry, IrOp::Argument(0), 0).unwrap();
    builder.terminate(entry, Terminator::Return(arg));
    builder.finish().unwrap()
}

#[test]
fn verify_rejects_entry_with_parameters() {
    let mut function = valid_function();
    function.blocks[0]
        .params
        .push(ValueId(function.value_count));
    function.value_count += 1;
    assert_eq!(function.verify(), Err(VerifyError::BadEntry));
    function.entry = BlockId(9);
    assert_eq!(function.verify(), Err(VerifyError::BadEntry));
}

#[test]
fn verify_rejects_duplicate_and_undefined_values() {
    let mut function = valid_function();
    function.blocks[0].insts[0].result = Some(ValueId(0));
    let duplicate = function.blocks[0].insts[0].clone();
    function.blocks[0].insts.push(duplicate);
    assert_eq!(
        function.verify(),
        Err(VerifyError::DuplicateDefinition(ValueId(0)))
    );

    let mut function = valid_function();
    function.value_count = 3;
    assert_eq!(
        function.verify(),
        Err(VerifyError::UndefinedValue(ValueId(1)))
    );

    let mut function = valid_function();
    function.blocks[0].terminator = Terminator::Return(ValueId(7));
    assert_eq!(
        function.verify(),
        Err(VerifyError::ValueOutOfRange(ValueId(7)))
    );
}

#[test]
fn verify_rejects_use_before_definition() {
    // v0 is returned by an instruction that precedes its own definition.
    let function = IrFunction {
        name: String::new(),
        param_count: 0,
        blocks: vec![js::jit::IrBlock {
            params: vec![],
            insts: vec![
                js::jit::IrInst {
                    result: Some(ValueId(1)),
                    op: IrOp::Unary {
                        op: UnaryOperator::Not,
                        operand: ValueId(0),
                    },
                    bytecode_offset: 0,
                },
                js::jit::IrInst {
                    result: Some(ValueId(0)),
                    op: IrOp::Constant(Constant::Null),
                    bytecode_offset: 1,
                },
            ],
            terminator: Terminator::Return(ValueId(1)),
            start_offset: 0,
        }],
        entry: BlockId(0),
        locals: vec![],
        value_count: 2,
        deopt_sites: vec![],
    };
    assert_eq!(
        function.verify(),
        Err(VerifyError::UseBeforeDefinition {
            block: BlockId(0),
            value: ValueId(0)
        })
    );
}

#[test]
fn verify_rejects_non_dominating_definitions() {
    // b0 branches to b1/b2; b1 defines v, b2 returns it.
    let mut builder = IrBuilder::new("f", 1);
    let b0 = builder.new_block(0, 0);
    let b1 = builder.new_block(0, 1);
    let b2 = builder.new_block(0, 2);
    let arg = builder.push(b0, IrOp::Argument(0), 0).unwrap();
    builder.terminate(
        b0,
        Terminator::Branch {
            condition: arg,
            if_true: Edge {
                target: b1,
                args: vec![],
            },
            if_false: Edge {
                target: b2,
                args: vec![],
            },
        },
    );
    let v = const_inst(&mut builder, b1, 1.0);
    builder.terminate(b1, Terminator::Return(v));
    builder.terminate(b2, Terminator::Return(v));
    assert_eq!(
        builder.finish(),
        Err(VerifyError::UseBeforeDefinition {
            block: b2,
            value: v
        })
    );
}

#[test]
fn verify_rejects_bad_edges_and_unreachable_blocks() {
    let mut function = valid_function();
    function.blocks[0].terminator = Terminator::Jump(Edge {
        target: BlockId(5),
        args: vec![],
    });
    assert_eq!(
        function.verify(),
        Err(VerifyError::UnknownBlock(BlockId(5)))
    );

    let mut builder = IrBuilder::new("f", 0);
    let entry = builder.new_block(0, 0);
    let target = builder.new_block(2, 1);
    let v = const_inst(&mut builder, entry, 1.0);
    builder.terminate(
        entry,
        Terminator::Jump(Edge {
            target,
            args: vec![v],
        }),
    );
    let first = builder.params(target)[0];
    builder.terminate(target, Terminator::Return(first));
    assert_eq!(
        builder.finish(),
        Err(VerifyError::EdgeArityMismatch {
            target,
            expected: 2,
            found: 1
        })
    );

    let mut builder = IrBuilder::new("f", 0);
    let entry = builder.new_block(0, 0);
    let orphan = builder.new_block(0, 1);
    let v = const_inst(&mut builder, entry, 1.0);
    builder.terminate(entry, Terminator::Return(v));
    let w = const_inst(&mut builder, orphan, 2.0);
    builder.terminate(orphan, Terminator::Return(w));
    assert_eq!(builder.finish(), Err(VerifyError::UnreachableBlock(orphan)));
}

#[test]
fn verify_rejects_bad_locals_and_result_slots() {
    let mut builder = IrBuilder::new("f", 0);
    let entry = builder.new_block(0, 0);
    let v = const_inst(&mut builder, entry, 1.0);
    builder.push(entry, IrOp::LoadLocal(LocalId(3)), 0);
    builder.terminate(entry, Terminator::Return(v));
    assert_eq!(builder.finish(), Err(VerifyError::UnknownLocal(LocalId(3))));

    let mut builder = IrBuilder::new("f", 0);
    let entry = builder.new_block(0, 0);
    let constant = builder.new_local(IrLocal {
        name: "c".into(),
        kind: VarKind::Const,
        declared_at: 0,
    });
    let v = const_inst(&mut builder, entry, 1.0);
    builder.push(
        entry,
        IrOp::StoreLocal {
            local: constant,
            value: v,
        },
        0,
    );
    builder.terminate(entry, Terminator::Return(v));
    assert_eq!(builder.finish(), Err(VerifyError::StoreToConst(constant)));

    let mut function = valid_function();
    function.blocks[0].insts[0].result = None;
    assert_eq!(
        function.verify(),
        Err(VerifyError::ResultMismatch {
            block: BlockId(0),
            index: 0
        })
    );
}

// ----------------------------------------------------------------- lowering

#[test]
fn lowers_arithmetic_and_comparisons() {
    let function =
        lower_first_function("function f(a, b) { return (a + b) * 2 > 10; } f(1, 2)").unwrap();
    function.verify().unwrap();
    assert_eq!(function.name, "f");
    assert_eq!(function.param_count, 2);
    let operators: Vec<BinaryOperator> = ops(&function)
        .into_iter()
        .filter_map(|op| match op {
            IrOp::Binary { op, .. } => Some(*op),
            _ => None,
        })
        .collect();
    assert_eq!(
        operators,
        [
            BinaryOperator::Add,
            BinaryOperator::Multiply,
            BinaryOperator::Greater
        ]
    );
    assert!(matches!(
        function.blocks.last().unwrap().terminator,
        Terminator::Return(_)
    ));
}

#[test]
fn lowering_preserves_left_to_right_operand_order() {
    let function = lower_first_function("function f(a, b) { return a - b; } f(1, 2)").unwrap();
    let args: Vec<&IrOp> = ops(&function)
        .into_iter()
        .filter(|op| matches!(op, IrOp::Argument(_)))
        .collect();
    assert_eq!(args, [&IrOp::Argument(0), &IrOp::Argument(1)]);
    let (lhs, rhs) = ops(&function)
        .into_iter()
        .find_map(|op| match op {
            IrOp::Binary { lhs, rhs, .. } => Some((*lhs, *rhs)),
            _ => None,
        })
        .unwrap();
    assert!(lhs < rhs, "lhs is evaluated before rhs");
}

#[test]
fn lowers_unary_operators() {
    let function = lower_first_function("function f(a) { return !(-a); } f(1)").unwrap();
    let unary: Vec<UnaryOperator> = ops(&function)
        .into_iter()
        .filter_map(|op| match op {
            IrOp::Unary { op, .. } => Some(*op),
            _ => None,
        })
        .collect();
    assert_eq!(unary, [UnaryOperator::Negate, UnaryOperator::Not]);
}

#[test]
fn lowers_locals_with_declaration_initialization_and_assignment() {
    let function =
        lower_first_function("function f(a) { let s = 1; s = s + a; return s; } f(2)").unwrap();
    assert!(
        function
            .locals
            .iter()
            .any(|l| l.name == "s" && l.kind == VarKind::Let)
    );
    let all = ops(&function);
    assert!(all.iter().any(|op| matches!(op, IrOp::DeclareLocal(_))));
    assert!(all.iter().any(|op| matches!(op, IrOp::InitLocal { .. })));
    assert!(all.iter().any(|op| matches!(op, IrOp::StoreLocal { .. })));
    assert!(all.iter().any(|op| matches!(op, IrOp::LoadLocal(_))));
}

#[test]
fn lowers_calls_through_the_vm_boundary() {
    let function = lower_first_function("function f(g, x) { return g(x, 1); } f(0, 0)").unwrap();
    let call = ops(&function)
        .into_iter()
        .find_map(|op| match op {
            IrOp::Call { callee, args } => Some((*callee, args.clone())),
            _ => None,
        })
        .expect("a call");
    assert_eq!(call.1.len(), 2, "arguments stay in source order");
    assert!(!call.1.contains(&call.0));
}

#[test]
fn lowers_branches_and_loops() {
    let source = "function f(a, b) { let s = 0; while (a < b) { s = s + a; a = a + 1; } if (s > 3) { return s; } return 0; } f(1, 5)";
    let function = lower_first_function(source).unwrap();
    function.verify().unwrap();
    let branches = function
        .blocks
        .iter()
        .filter(|block| matches!(block.terminator, Terminator::Branch { .. }))
        .count();
    assert_eq!(branches, 2, "loop condition and if condition");
    // The loop has a back edge: some block jumps to an earlier block.
    let has_back_edge = function.blocks.iter().enumerate().any(|(index, block)| {
        block
            .terminator
            .edges()
            .iter()
            .any(|edge| (edge.target.0 as usize) <= index)
    });
    assert!(has_back_edge);
    let returns = function
        .blocks
        .iter()
        .filter(|block| matches!(block.terminator, Terminator::Return(_)))
        .count();
    assert!(returns >= 2);
}

#[test]
fn lowers_conditionals_and_short_circuit_operators_with_merged_stacks() {
    for source in [
        "function f(x) { return x > 1 ? x * 2 : -x; } f(3)",
        "function f(a, b) { return a && b; } f(1, 2)",
        "function f(a, b) { return a || b || 7; } f(0, 0)",
    ] {
        let function = lower_first_function(source).unwrap_or_else(|e| panic!("{source}: {e}"));
        function.verify().unwrap();
        assert!(
            function.blocks.iter().any(|block| !block.params.is_empty()),
            "{source} merges a value through block parameters"
        );
    }
}

#[test]
fn loop_bodies_redeclare_their_locals_each_iteration() {
    let function = lower_first_function(
        "function f(n) { let t = 0; while (n > 0) { let step = 1; t = t + step; n = n - step; } return t; } f(3)",
    )
    .unwrap();
    let declares_step = function
        .blocks
        .iter()
        .flat_map(|block| &block.insts)
        .filter(|inst| match inst.op {
            IrOp::DeclareLocal(local) => function.locals[local.0 as usize].name == "step",
            _ => false,
        })
        .count();
    assert_eq!(
        declares_step, 1,
        "one declaration site inside the loop body"
    );
    let step_locals = function.locals.iter().filter(|l| l.name == "step").count();
    assert_eq!(step_locals, 1, "one LocalId per declaration site");
}

#[test]
fn lowers_stack_shuffle_instructions() {
    let chunk = hand_chunk(
        vec![
            Instruction::Constant(0),
            Instruction::Constant(1),
            Instruction::Constant(2),
            Instruction::MoveTop(2),
            Instruction::Dup2,
            Instruction::Swap,
            Instruction::Dup,
            Instruction::Pop,
            Instruction::Return,
        ],
        vec![Value::Number(1.0), Value::Boolean(true), Value::Null],
    );
    let function = lower_chunk(&chunk).unwrap();
    // [1,true,null] -MoveTop(2)-> [null,1,true] -Dup2-> [null,1,true,1,true]
    // -Swap-> [null,1,true,true,1] ... returns the top, the number 1.
    let Terminator::Return(returned) = function.blocks[0].terminator else {
        panic!("expected return");
    };
    assert_eq!(returned, ValueId(0), "value 1.0 is the first constant");
}

#[test]
fn return_with_empty_stack_yields_undefined() {
    let chunk = hand_chunk(vec![Instruction::Return], vec![]);
    let function = lower_chunk(&chunk).unwrap();
    assert_eq!(
        function.blocks[0].insts[0].op,
        IrOp::Constant(Constant::Undefined)
    );
}

#[test]
fn constants_are_bit_exact() {
    let chunk = hand_chunk(
        vec![Instruction::Constant(0), Instruction::Return],
        vec![Value::Number(-0.0)],
    );
    let function = lower_chunk(&chunk).unwrap();
    let IrOp::Constant(Constant::Number(n)) = function.blocks[0].insts[0].op else {
        panic!("expected a number");
    };
    assert!(n.is_sign_negative() && n == 0.0);
}

#[test]
fn lowering_is_deterministic() {
    let source =
        "function f(a, b) { let s = 0; while (a < b) { s = s + a; a = a + 1; } return s; } f(1, 3)";
    // Lower one compiled chunk twice: this tests the lowerer, not the
    // bytecode compiler's declaration order.
    let chunk = compile(&parse(source).unwrap()).unwrap();
    let first = lower_function(&chunk.functions[0]).unwrap();
    let second = lower_function(&chunk.functions[0]).unwrap();
    assert_eq!(first, second);
    assert_eq!(first.to_string(), second.to_string());
}

#[test]
fn unreachable_unsupported_code_does_not_block_lowering() {
    let chunk = hand_chunk(
        vec![
            Instruction::Constant(0),
            Instruction::Return,
            Instruction::LoadThis,
            Instruction::Return,
        ],
        vec![Value::Number(1.0)],
    );
    assert!(lower_chunk(&chunk).is_ok());
}

// ---------------------------------------------------------------- fallback

#[test]
fn unsupported_instructions_fail_explicitly() {
    let cases: &[(&str, &str)] = &[
        ("function f() { return g(1); } f()", "LoadUnresolved"),
        ("function f(o) { return o.x; } f({})", "LoadProperty"),
        ("function f() { return 'hi'; } f()", "Constant"),
        (
            "function f() { const c = 1; c = 2; return c; } f()",
            "StoreLocal",
        ),
        ("function f() { return () => 1; } f()", "MakeFunction"),
        (
            "function f() { try { return 1; } catch (e) { return 2; } } f()",
            "EnterTry",
        ),
        ("function f(a, b) { return a in b; } f(1, {})", "Binary"),
        ("function f(a) { return a ?? 1; } f(0)", "JumpIfNullish"),
        ("function f(a) { return [a]; } f(0)", "NewArray"),
    ];
    for (source, expected) in cases {
        let error = lower_first_function(source).expect_err(source);
        let LowerError::Unsupported { instruction, .. } = &error else {
            panic!("{source}: expected Unsupported, got {error}");
        };
        assert!(
            format!("{instruction:?}").starts_with(expected),
            "{source}: got {instruction:?}"
        );
        assert!(error.is_unsupported());
    }
}

#[test]
fn top_level_scripts_with_globals_are_unsupported() {
    let chunk = compile(&parse("let n = 2; n * 3").unwrap()).unwrap();
    let error = lower_chunk(&chunk).unwrap_err();
    assert!(matches!(
        error,
        LowerError::Unsupported {
            instruction: Instruction::DeclareGlobal { .. },
            ..
        }
    ));
}

#[test]
fn failed_lowering_leaves_the_chunk_runnable_in_the_vm() {
    for source in [
        "let n = 2; n * 3",
        "function f(o) { return o.x + 1; } f({ x: 4 })",
        "function f() { return 'a' + 'b'; } f()",
    ] {
        let chunk = compile(&parse(source).unwrap()).unwrap();
        let before = chunk.clone();
        let _ = lower_chunk(&chunk).expect_err("outside the subset");
        for template in &chunk.functions {
            let _ = lower_function(template);
        }
        assert_eq!(chunk, before, "lowering must not mutate the chunk");
        assert_eq!(Vm::new().execute(&chunk), js::eval(source), "{source}");
    }
}

#[test]
fn every_supported_function_lowers_to_verified_ir() {
    for source in [
        "function f(a) { return a; } f(1)",
        "function f() { } f()",
        "function f(a, b) { if (a < b) return a; return b; } f(1, 2)",
        "function f(n) { let t = 0; while (n > 0) { t = t + n; n = n - 1; } return t; } f(4)",
        "function f(a) { var x = a; { let y = x; x = y + 1; } return x; } f(1)",
        "function f(a) { return a++ + --a; } f(1)",
    ] {
        let function = lower_first_function(source).unwrap_or_else(|e| panic!("{source}: {e}"));
        function
            .verify()
            .unwrap_or_else(|e| panic!("{source}: {e}"));
    }
}

// --------------------------------------------------------------- malformed

fn assert_malformed(chunk: &Chunk, expected: MalformedReason) {
    match lower_chunk(chunk) {
        Err(LowerError::Malformed { reason, .. }) => assert_eq!(reason, expected),
        other => panic!("expected {expected:?}, got {other:?}"),
    }
}

#[test]
fn malformed_chunks_are_reported_not_panicked() {
    assert_malformed(&Chunk::new(), MalformedReason::EmptyChunk);
    assert_malformed(
        &hand_chunk(vec![Instruction::Constant(0)], vec![Value::Null]),
        MalformedReason::FallsOffEnd,
    );
    assert_malformed(
        &hand_chunk(vec![Instruction::Jump(9)], vec![]),
        MalformedReason::JumpOutOfRange { target: 9 },
    );
    assert_malformed(
        &hand_chunk(vec![Instruction::Pop], vec![]),
        MalformedReason::StackUnderflow,
    );
    assert_malformed(
        &hand_chunk(
            vec![
                Instruction::Binary(BinaryOperator::Add),
                Instruction::Return,
            ],
            vec![],
        ),
        MalformedReason::StackUnderflow,
    );
    assert_malformed(
        &hand_chunk(vec![Instruction::Constant(4), Instruction::Return], vec![]),
        MalformedReason::BadConstantIndex(4),
    );
    assert_malformed(
        &hand_chunk(vec![Instruction::ExitScope], vec![]),
        MalformedReason::NoScope,
    );
    assert_malformed(
        &hand_chunk(vec![Instruction::MoveTop(3), Instruction::Return], vec![]),
        MalformedReason::StackUnderflow,
    );
}

#[test]
fn malformed_scope_and_binding_use_is_reported() {
    let load = |slot| Instruction::LoadLocal {
        depth: 0,
        slot,
        name: 0,
    };
    assert_malformed(
        &hand_chunk(
            vec![Instruction::EnterScope(1), load(5), Instruction::Return],
            vec![],
        ),
        MalformedReason::SlotOutOfRange { slot: 5 },
    );
    assert_malformed(
        &hand_chunk(
            vec![Instruction::EnterScope(1), load(0), Instruction::Return],
            vec![],
        ),
        MalformedReason::UndeclaredBinding { slot: 0 },
    );
    assert_malformed(
        &hand_chunk(
            vec![
                Instruction::EnterScope(1),
                Instruction::DeclareLocal {
                    slot: 0,
                    kind: VarKind::Let,
                    name: 7,
                },
                Instruction::Return,
            ],
            vec![],
        ),
        MalformedReason::BadNameIndex(7),
    );
    assert_malformed(
        &hand_chunk(
            vec![
                Instruction::DeclareLocal {
                    slot: 0,
                    kind: VarKind::Let,
                    name: 0,
                },
                Instruction::Return,
            ],
            vec![],
        ),
        MalformedReason::NoScope,
    );
}

#[test]
fn inconsistent_merges_are_reported() {
    // Offset 3 is reached by the branch with one stack value and by the
    // fallthrough path, which pushed a second one first.
    let chunk = hand_chunk(
        vec![
            Instruction::Constant(0),
            Instruction::JumpIfFalse(3),
            Instruction::Constant(0),
            Instruction::Return,
        ],
        vec![Value::Boolean(true)],
    );
    assert_malformed(&chunk, MalformedReason::InconsistentMerge { target: 3 });
}

#[test]
fn a_loop_that_grows_the_stack_is_rejected() {
    let chunk = hand_chunk(
        vec![Instruction::Constant(0), Instruction::Jump(0)],
        vec![Value::Number(1.0)],
    );
    assert_malformed(&chunk, MalformedReason::InconsistentMerge { target: 0 });
}
