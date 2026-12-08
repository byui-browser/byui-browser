use js::ast::{
    BinaryOperator as B, Expr, LogicalOperator as L, Statement as S, UnaryOperator as U, VarKind,
};
use js::{Program, parse};

fn id(name: &str) -> Expr {
    Expr::Identifier(name.into())
}
fn binary(left: Expr, operator: B, right: Expr) -> Expr {
    Expr::Binary {
        left: Box::new(left),
        operator,
        right: Box::new(right),
    }
}
fn logical(left: Expr, operator: L, right: Expr) -> Expr {
    Expr::Logical {
        left: Box::new(left),
        operator,
        right: Box::new(right),
    }
}
fn expression(source: &str) -> Expr {
    let program = parse(source).unwrap();
    assert_eq!(program.body.len(), 1);
    match program.body.into_iter().next().unwrap() {
        S::Expression(expr) => expr,
        other => panic!("Expected expression, got {other:?}"),
    }
}

#[test]
fn parses_representative_complete_program() {
    let source = "var count; let x = 1 + 2; const limit = 5;
        function add(a, b) { return a + b; }
        while (x < limit) { x = add(x, 1); }
        if (x >= limit) { count = x; } else count = 0;";
    assert_eq!(
        parse(source).unwrap(),
        Program {
            body: vec![
                S::VariableDeclaration {
                    kind: VarKind::Var,
                    name: "count".into(),
                    init: None
                },
                S::VariableDeclaration {
                    kind: VarKind::Let,
                    name: "x".into(),
                    init: Some(binary(Expr::Number(1.0), B::Add, Expr::Number(2.0)))
                },
                S::VariableDeclaration {
                    kind: VarKind::Const,
                    name: "limit".into(),
                    init: Some(Expr::Number(5.0))
                },
                S::FunctionDeclaration {
                    name: "add".into(),
                    params: vec!["a".into(), "b".into()],
                    body: vec![S::Return(Some(binary(id("a"), B::Add, id("b"))))],
                    flags: Default::default(),
                },
                S::While {
                    condition: binary(id("x"), B::Less, id("limit")),
                    body: Box::new(S::Block(vec![S::Expression(Expr::Assign {
                        name: "x".into(),
                        value: Box::new(Expr::Call {
                            position: Default::default(),
                            callee: Box::new(id("add")),
                            arguments: vec![id("x"), Expr::Number(1.0)]
                        })
                    })]))
                },
                S::If {
                    condition: binary(id("x"), B::GreaterEqual, id("limit")),
                    then_branch: Box::new(S::Block(vec![S::Expression(Expr::Assign {
                        name: "count".into(),
                        value: Box::new(id("x"))
                    })])),
                    else_branch: Some(Box::new(S::Expression(Expr::Assign {
                        name: "count".into(),
                        value: Box::new(Expr::Number(0.0))
                    })))
                },
            ]
        }
    );
}

#[test]
fn preserves_precedence_and_logical_short_circuit_structure() {
    assert_eq!(
        expression("a || b && c == d < e + f * g"),
        logical(
            id("a"),
            L::Or,
            logical(
                id("b"),
                L::And,
                binary(
                    id("c"),
                    B::Equal,
                    binary(
                        id("d"),
                        B::Less,
                        binary(id("e"), B::Add, binary(id("f"), B::Multiply, id("g")))
                    )
                )
            )
        )
    );
    assert_eq!(
        expression("(1 + 2) * 3"),
        binary(
            binary(Expr::Number(1.0), B::Add, Expr::Number(2.0)),
            B::Multiply,
            Expr::Number(3.0)
        )
    );
    assert_eq!(
        expression("8 - 4 - 2"),
        binary(
            binary(Expr::Number(8.0), B::Subtract, Expr::Number(4.0)),
            B::Subtract,
            Expr::Number(2.0)
        )
    );
    assert_eq!(
        expression("1 - -2 / 4"),
        binary(
            Expr::Number(1.0),
            B::Subtract,
            binary(
                Expr::Unary {
                    operator: U::Negate,
                    operand: Box::new(Expr::Number(2.0))
                },
                B::Divide,
                Expr::Number(4.0)
            )
        )
    );
}

#[test]
fn assignments_are_right_associative_and_calls_bind_before_unary() {
    assert_eq!(
        expression("a = b = !factory()(c = 2, -3)"),
        Expr::Assign {
            name: "a".into(),
            value: Box::new(Expr::Assign {
                name: "b".into(),
                value: Box::new(Expr::Unary {
                    operator: U::Not,
                    operand: Box::new(Expr::Call {
                        position: Default::default(),
                        callee: Box::new(Expr::Call {
                            position: Default::default(),
                            callee: Box::new(id("factory")),
                            arguments: vec![]
                        }),
                        arguments: vec![
                            Expr::Assign {
                                name: "c".into(),
                                value: Box::new(Expr::Number(2.0))
                            },
                            Expr::Unary {
                                operator: U::Negate,
                                operand: Box::new(Expr::Number(3.0))
                            }
                        ],
                    }),
                })
            }),
        }
    );
}

#[test]
fn parses_all_supported_comparisons() {
    for (symbol, operator) in [
        ("<", B::Less),
        ("<=", B::LessEqual),
        (">", B::Greater),
        (">=", B::GreaterEqual),
        ("==", B::Equal),
        ("!=", B::NotEqual),
        ("===", B::StrictEqual),
        ("!==", B::StrictNotEqual),
    ] {
        assert_eq!(
            expression(&format!("a {symbol} b")),
            binary(id("a"), operator, id("b"))
        );
    }
}

#[test]
fn parses_literals_and_empty_programs() {
    assert_eq!(parse(" \n\t").unwrap(), Program::default());
    assert_eq!(
        parse("'hi\\n'; true; false; null; undefined; 1.5e2")
            .unwrap()
            .body,
        vec![
            S::Expression(Expr::String("hi\n".into())),
            S::Expression(Expr::Boolean(true)),
            S::Expression(Expr::Boolean(false)),
            S::Expression(Expr::Null),
            S::Expression(Expr::Undefined),
            S::Expression(Expr::Number(150.0))
        ]
    );
    assert_eq!(parse("{}").unwrap().body, vec![S::Block(vec![])]);
}

#[test]
fn else_binds_to_nearest_if() {
    let program = parse("if (a) if (b) x(); else y();").unwrap();
    let S::If {
        then_branch,
        else_branch,
        ..
    } = &program.body[0]
    else {
        panic!()
    };
    assert!(else_branch.is_none());
    assert!(matches!(
        then_branch.as_ref(),
        S::If {
            else_branch: Some(_),
            ..
        }
    ));
}

#[test]
fn follows_documented_semicolon_policy() {
    for source in [
        "let x",
        "{ let x = 1 }",
        "function f() { return }",
        "if (x) { x() } else { y() }",
        "function f() { return; return\n1 }",
        "function f() {} f()",
    ] {
        assert!(parse(source).is_ok(), "{source}");
    }
    assert_eq!(
        parse("function f() { return\n1 }").unwrap().body,
        vec![S::FunctionDeclaration {
            name: "f".into(),
            params: vec![],
            body: vec![S::Return(None), S::Expression(Expr::Number(1.0))],
            flags: Default::default(),
        }]
    );
    for source in ["a\nb", "let a = 1\nlet b = 2"] {
        assert!(parse(source).is_ok(), "{source}");
    }
    assert!(parse("if (x) x() else y()").is_err());
    assert!(parse("; a;;").is_ok());
}

#[test]
fn inserts_terminators_across_nested_blocks_and_keeps_explicit_semicolons() {
    let source = "function f() { let x = 1\n{ x = x + 1; }\nreturn x\n}\nf();";
    assert_eq!(
        parse(source).unwrap().body.len(),
        2,
        "the function and its explicit call remain separate statements"
    );
    assert!(parse("let a = 1;\nlet b = 2;").is_ok());
}

#[test]
fn return_line_terminator_produces_undefined() {
    assert_eq!(
        parse("function f() { return\n1; }").unwrap().body,
        vec![S::FunctionDeclaration {
            name: "f".into(),
            params: vec![],
            body: vec![S::Return(None), S::Expression(Expr::Number(1.0))],
            flags: Default::default(),
        }]
    );
    assert_eq!(
        parse("function f() { return /* comment\n */ 1; }")
            .unwrap()
            .body[0],
        S::FunctionDeclaration {
            name: "f".into(),
            params: vec![],
            body: vec![S::Return(None), S::Expression(Expr::Number(1.0))],
            flags: Default::default(),
        }
    );
}

#[test]
fn malformed_sources_return_errors_without_panicking() {
    for source in [
        "let = ;",
        "const x;",
        "let x =",
        "let a,, b;",
        "{",
        "}",
        "if",
        "if () {}",
        "if (x {}",
        "else {}",
        "while (true)",
        "function () {}",
        "function f(a b) {}",
        "function f()",
        "return 1;",
        "1 = 2",
        "f() = 1",
        "a + b = 1",
        "f(,)",
        "f(1,)",
        "f(1",
        "(1",
        "()",
        "1 +",
        "!",
        "@",
        "'unfinished",
        "1.2.3",
        "a & & b",
        "if (x) let y = 1;",
        "if (x) {} else const y = 1;",
        "while (x) function f() {}",
        "function f(a, a) {}",
        "1 /* unclosed",
        "a.",
        "a.1",
        "a.'b'",
        "a..b",
        "a[",
        "a[]",
        "a[1",
        ".a",
        "a.b() = 1",
        "a.b + 1 = 2",
    ] {
        let error = parse(source).expect_err(source);
        assert!(!error.message.is_empty());
        assert!(!error.context.is_empty());
        assert!(error.offset.is_some());
    }
}

#[test]
fn diagnostics_include_source_location_context_and_eof() {
    let error = parse("let x = 'é';\nlet = 2;").unwrap_err();
    assert_eq!(error.token_index, 6);
    assert_eq!(error.offset, Some(18));
    assert_eq!((error.line, error.column), (Some(2), Some(5)));
    assert_eq!(error.context, "variable declaration");
    assert_eq!(error.found.as_deref(), Some("Assign"));
    assert!(error.to_string().contains("line 2, column 5"));
    let error = parse("f(1").unwrap_err();
    assert_eq!(error.offset, Some(3));
    assert_eq!(error.found, None);
    assert_eq!(error.context, "call arguments");
}

#[test]
fn excessive_recursive_nesting_returns_an_error() {
    for source in [
        format!("{}1{}", "(".repeat(300), ")".repeat(300)),
        format!("{}1", "!".repeat(300)),
        format!("{}{}", "{".repeat(300), "}".repeat(300)),
        format!("{}1", "a=".repeat(300)),
    ] {
        assert!(parse(&source).unwrap_err().message.contains("nesting"));
    }
}

#[test]
fn long_flat_expression_chains_are_bounded() {
    // Chains are built in a loop rather than by recursion, so they need their
    // own limit to keep the resulting tree shallow enough to evaluate and drop.
    assert!(parse(&vec!["1"; 500].join("+")).is_ok());
    for source in [
        vec!["1"; 10_000].join("+"),
        vec!["a"; 10_000].join("||"),
        format!("f{}", "()".repeat(10_000)),
        format!("o{}", ".x".repeat(10_000)),
        format!("o{}", "[0]".repeat(10_000)),
    ] {
        assert!(parse(&source).unwrap_err().message.contains("nesting"));
    }
}

#[test]
fn bitwise_and_remainder_precedence_matches_javascript() {
    assert_eq!(
        expression("a | b ^ c & d == e"),
        binary(
            id("a"),
            B::BitwiseOr,
            binary(
                id("b"),
                B::BitwiseXor,
                binary(id("c"), B::BitwiseAnd, binary(id("d"), B::Equal, id("e")))
            )
        )
    );
    assert_eq!(
        expression("a < b << c + d % e"),
        binary(
            id("a"),
            B::Less,
            binary(
                id("b"),
                B::LeftShift,
                binary(id("c"), B::Add, binary(id("d"), B::Remainder, id("e")))
            )
        )
    );
    assert_eq!(
        expression("a && b | c"),
        logical(id("a"), L::And, binary(id("b"), B::BitwiseOr, id("c")))
    );
}

#[test]
fn var_is_allowed_as_a_single_statement_body() {
    assert!(parse("if (x) var y = 1; while (x) var z;").is_ok());
}

#[test]
fn every_prefix_of_a_program_can_be_parsed_without_panicking() {
    let source = "function f(a) { while (a > 0) { a = a - 1; } return a; } let x = f(2);";
    for end in 0..=source.len() {
        let _ = parse(&source[..end]);
    }
}

#[test]
fn parses_mixed_ascii_unicode_and_escaped_identifiers() {
    assert_eq!(
        expression(r"total + caf\u00e9 * 名\u{524D}"),
        binary(
            id("total"),
            B::Add,
            binary(id("café"), B::Multiply, id("名前"))
        )
    );
    assert!(parse(r"let \u0069f = 1;").is_err());
    assert!(parse(r"let a\u0020b = 1;").is_err());
}

#[test]
fn parses_declaration_lists_without_adding_a_block_scope() {
    for (keyword, kind) in [
        ("var", VarKind::Var),
        ("let", VarKind::Let),
        ("const", VarKind::Const),
    ] {
        let program = parse(&format!("{keyword} a = 1, b = 2;")).unwrap();
        assert_eq!(
            program.body,
            vec![S::VariableDeclarationList(vec![
                S::VariableDeclaration {
                    kind,
                    name: "a".into(),
                    init: Some(Expr::Number(1.0))
                },
                S::VariableDeclaration {
                    kind,
                    name: "b".into(),
                    init: Some(Expr::Number(2.0))
                },
            ])]
        );
    }
}
